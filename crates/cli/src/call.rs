//! `appctl list` and `appctl call`: the CLI transport over the engine registry.
//!
//! `call` prints the command's bare typed `Output` as JSON on stdout (the same
//! body the HTTP API returns), so it pipes into `jq`. Errors go to stderr as
//! `error [CODE]: message` with a non-zero exit code.

use comfy_table::{presets::UTF8_FULL_CONDENSED, Table};
use engine::{AppContext, CommandError, CommandRegistry, Ctx, ErrorCode};
use serde_json::Value;
use std::time::{Duration, Instant};

/// Parse `30s`, `500ms`, `2m` or bare seconds.
pub(crate) fn parse_timeout(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let invalid = || format!("invalid timeout '{s}' (use e.g. '30s', '500ms', '2m')");
    // `try_from_secs_f64` so a negative, non-finite or overflowing value is an
    // `Err` instead of a panic.
    if let Some(ms) = s.strip_suffix("ms") {
        ms.trim()
            .parse::<u64>()
            .map(Duration::from_millis)
            .map_err(|_| invalid())
    } else if let Some(sec) = s.strip_suffix('s') {
        let v: f64 = sec.trim().parse().map_err(|_| invalid())?;
        Duration::try_from_secs_f64(v).map_err(|_| invalid())
    } else if let Some(min) = s.strip_suffix('m') {
        let v: f64 = min.trim().parse().map_err(|_| invalid())?;
        Duration::try_from_secs_f64(v * 60.0).map_err(|_| invalid())
    } else {
        s.parse::<u64>()
            .map(Duration::from_secs)
            .map_err(|_| invalid())
    }
}

/// Exit code for an error: 2 for caller mistakes (like a usage error), 1 else.
fn exit_code(code: ErrorCode) -> i32 {
    match code {
        ErrorCode::InvalidInput | ErrorCode::NotFound => 2,
        _ => 1,
    }
}

fn fail(code: ErrorCode, message: impl std::fmt::Display) -> ! {
    eprintln!("error [{code}]: {message}");
    std::process::exit(exit_code(code));
}

/// `appctl list`: every CLI-exposed command with its risk and description.
pub(crate) fn cmd_list(registry: &CommandRegistry, json: bool) {
    let schemas: Vec<_> = registry
        .schemas()
        .into_iter()
        .filter(|s| s.expose.cli)
        .collect();
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&schemas).unwrap_or_default()
        );
        return;
    }
    let mut table = Table::new();
    table.load_preset(UTF8_FULL_CONDENSED);
    table.set_header(["command", "risk", "surfaces", "description"]);
    for s in schemas {
        let surfaces = [
            ("cli", s.expose.cli),
            ("api", s.expose.api),
            ("mcp", s.expose.mcp),
        ]
        .iter()
        .filter(|(_, on)| *on)
        .map(|(n, _)| *n)
        .collect::<Vec<_>>()
        .join(",");
        let risk = serde_json::to_value(s.risk)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        table.add_row([s.name, risk, surfaces, s.description]);
    }
    println!("{table}");
}

/// `appctl call <cmd> --args '<json>'`.
pub(crate) async fn cmd_call(
    caps: &AppContext,
    registry: &CommandRegistry,
    cmd: &str,
    args: &str,
    timeout: Option<String>,
) {
    if !matches!(registry.schema(cmd), Some(s) if s.expose.cli) {
        fail(
            ErrorCode::NotFound,
            format!("unknown command: {cmd} (run `appctl list`)"),
        );
    }
    let args: Value = serde_json::from_str(args).unwrap_or_else(|e| {
        fail(
            ErrorCode::InvalidInput,
            format!("--args is not valid JSON: {e}"),
        )
    });
    let timeout =
        timeout.map(|t| parse_timeout(&t).unwrap_or_else(|m| fail(ErrorCode::InvalidInput, m)));

    let mut cx = Ctx::new(caps);
    let started = Instant::now();
    if let Some(t) = timeout {
        cx = cx.with_deadline(started + t);
    }
    let fut = registry.call(cmd, args, &cx);
    let result = match timeout {
        Some(t) => tokio::time::timeout(t, fut)
            .await
            .unwrap_or(Err(CommandError::Timeout)),
        None => fut.await,
    };
    tracing::debug!(run_id = %cx.request_id, elapsed_ms = started.elapsed().as_millis() as u64, "call finished");
    match result {
        Ok(out) => println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default()),
        Err(e) => fail(e.error_code(), e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_timeouts() {
        assert_eq!(parse_timeout("500ms"), Ok(Duration::from_millis(500)));
        assert_eq!(parse_timeout("2s"), Ok(Duration::from_secs(2)));
        assert_eq!(parse_timeout("1m"), Ok(Duration::from_secs(60)));
        assert_eq!(parse_timeout("7"), Ok(Duration::from_secs(7)));
        assert!(parse_timeout("-1s").is_err());
        assert!(parse_timeout("abc").is_err());
    }

    #[test]
    fn caller_errors_exit_2() {
        assert_eq!(exit_code(ErrorCode::InvalidInput), 2);
        assert_eq!(exit_code(ErrorCode::InternalError), 1);
    }
}
