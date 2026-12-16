//! [`EnhancedTool`]: what an enhancer gets. Runs the pure command, reports
//! client capabilities, asks the user for input, and collects the extra MCP
//! content (app reference, text blocks) for the result.
//!
//! Asking the user takes one of two routes, invisible to the enhancer:
//!
//! - **in band** (handshake-era session with a back-channel, i.e. stdio): an
//!   `elicitation/create` request is sent and awaited mid-call;
//! - **multi round-trip** (2026-07-28, any transport, see [`crate::mrtr`]):
//!   the first unanswered `elicit` ends the round with an
//!   `InputRequiredResult`, and the enhancer runs again on the client's retry
//!   with the answer in hand.

use crate::mrtr::{Mrtr, State, MAX_ROUNDS};
use engine::{AppContext, CommandError, CommandRegistry, CommandSchema, Ctx, Identity, Surface};
use rmcp::model::{
    ContentBlock, ElicitRequest, ElicitRequestParams, ElicitResult, ElicitationAction,
    ElicitationSchema, InputRequest, InputRequests, InputRequiredResult, InputResponses,
    ProtocolVersion,
};
use rmcp::service::{ElicitationMode, ElicitationSafe, Peer, RequestContext};
use rmcp::RoleServer;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Marker error that ends an MRTR round. It never reaches the client: the
/// server answers with the pending `InputRequiredResult` instead.
const AWAITING_INPUT: &str = "waiting for the user's answer";

/// The user's answer to [`EnhancedTool::elicit`].
#[derive(Debug)]
pub enum Elicited<T> {
    Accepted(T),
    Declined,
    Cancelled,
}

/// What the pure command did during this call, as the crash fallback needs it.
#[derive(Debug, Default)]
enum CallState {
    #[default]
    NotCalled,
    Done(Value),
    /// The command's own error was returned to the enhancer.
    Failed,
}

/// How [`McpServer`](crate::McpServer) answers after an enhancer failed.
pub(crate) enum Recovery {
    /// This is the result (the command's own error, or its completed output).
    Answer(Result<Value, CommandError>),
    /// The command never ran and is read-only: run it headless.
    RerunHeadless,
}

/// How this call can reach the user.
pub(crate) enum Channel {
    /// The client cannot be asked (no capability, or no back-channel).
    None,
    /// `elicitation/create` over the session's back-channel.
    InBand(Peer<RoleServer>),
    /// 2026-07-28 `InputRequiredResult` rounds.
    Rounds(Box<Round>),
}

/// One MRTR round: what the client has answered so far, and what this round
/// still needs to ask.
pub(crate) struct Round {
    mrtr: Arc<Mrtr>,
    binding: Vec<u8>,
    flow: String,
    /// The flow's fixed deadline (unix ms), carried in every state.
    exp: i64,
    /// Rounds already issued for this call (0 on the first request).
    round: u32,
    /// True when this request carried a verified `requestState`.
    resumed: bool,
    answers: BTreeMap<String, Value>,
    /// Questions asked so far in this run of the enhancer.
    asked: usize,
    pending: Option<(String, InputRequest)>,
}

impl Round {
    /// A first request (`state` is `None`), or a retry whose `requestState`
    /// was already verified and opened.
    pub(crate) fn new(
        mrtr: Arc<Mrtr>,
        binding: Vec<u8>,
        state: Option<State>,
        responses: Option<InputResponses>,
    ) -> Self {
        let resumed = state.is_some();
        let State {
            flow,
            round,
            mut answers,
            pending,
            exp,
            ..
        } = state.unwrap_or_default();
        // Only answers to the questions this state asked count; anything else
        // in `inputResponses` is ignored, and without a state nothing is
        // pending, so answers cannot skip a question. A malformed answer is
        // dropped, so the question is asked again.
        let exp = if resumed { exp } else { mrtr.flow_deadline() };
        let mut responses = responses.unwrap_or_default();
        for key in pending {
            if let Some(v) = responses.remove(&key) {
                if serde_json::from_value::<ElicitResult>(v.clone()).is_ok() {
                    answers.insert(key, v);
                }
            }
        }
        Self {
            mrtr,
            binding,
            flow: if resumed { flow } else { engine::new_run_id() },
            exp,
            round,
            resumed,
            answers,
            asked: 0,
            pending: None,
        }
    }
}

pub struct EnhancedTool {
    pub schema: CommandSchema,
    /// The tool arguments as received (an object, or `Null` for none).
    pub input: Value,
    caps: Arc<AppContext>,
    registry: Arc<CommandRegistry>,
    request_id: String,
    identity: Option<Identity>,
    channel: Channel,
    apps_enabled: bool,
    state: CallState,
    pub(crate) app_uri: Option<String>,
    pub(crate) extra_content: Vec<ContentBlock>,
}

impl EnhancedTool {
    /// `cx` is the request's own context: the command runs with its id and
    /// identity.
    pub(crate) fn new(
        server: &crate::McpServer,
        schema: &CommandSchema,
        input: Value,
        cx: &Ctx<'_>,
        channel: Channel,
    ) -> Self {
        Self {
            schema: schema.clone(),
            input,
            caps: server.caps.clone(),
            registry: server.registry.clone(),
            request_id: cx.request_id.clone(),
            identity: cx.identity.clone(),
            channel,
            apps_enabled: server.options.apps,
            state: CallState::NotCalled,
            app_uri: None,
            extra_content: Vec::new(),
        }
    }

    /// Run the pure command with [`input`](Self::input). The result is kept
    /// so the crash fallback can answer with it instead of running it twice.
    ///
    /// In a multi round-trip call the command never runs in a round that
    /// still has a question outstanding, and a mutating command resumed from
    /// a `requestState` first claims that flow (single use), so a replayed
    /// retry cannot run it a second time.
    pub async fn call(&mut self) -> Result<Value, CommandError> {
        // A second call returns the first success: never run a command twice.
        if let CallState::Done(v) = &self.state {
            return Ok(v.clone());
        }
        if let Channel::Rounds(r) = &self.channel {
            if r.pending.is_some() {
                return Err(CommandError::Internal(AWAITING_INPUT.into()));
            }
            if r.resumed && self.schema.mutating {
                let subject = self
                    .identity
                    .as_ref()
                    .map_or("anonymous", |i| i.subject.as_str());
                let claimed = r
                    .mrtr
                    .consume(
                        &self.caps,
                        subject,
                        &self.schema.name,
                        &r.flow,
                        r.exp,
                        &self.input,
                    )
                    .await;
                if let Err(e) = claimed {
                    self.state = CallState::Failed;
                    return Err(e);
                }
            }
        }
        let cx = Ctx::new(&self.caps)
            .with_request_id(self.request_id.clone())
            .with_identity(self.identity.clone());
        let result = self
            .registry
            .call(Surface::Mcp, &self.schema.name, self.input.clone(), &cx)
            .await;
        self.state = match &result {
            Ok(v) => CallState::Done(v.clone()),
            Err(_) => CallState::Failed,
        };
        result
    }

    /// The enhancer failed with `err`. A failure of the command itself is the
    /// answer; a completed output is reused; a command that never ran is
    /// re-run headless only when that is safe (read-only, and not the
    /// caller's mistake). A mutating command never runs twice.
    pub(crate) fn recover(&mut self, err: CommandError) -> Recovery {
        match std::mem::take(&mut self.state) {
            CallState::Failed => Recovery::Answer(Err(err)),
            CallState::Done(v) => {
                tracing::warn!(tool = %self.schema.name, error = %err, "enhancer failed after the call; using its result");
                Recovery::Answer(Ok(v))
            }
            CallState::NotCalled if self.schema.mutating || err.is_client_error() => {
                Recovery::Answer(Err(err))
            }
            CallState::NotCalled => {
                tracing::warn!(tool = %self.schema.name, error = %err, "enhancer failed; running headless");
                self.app_uri = None;
                self.extra_content.clear();
                Recovery::RerunHeadless
            }
        }
    }

    /// True when [`elicit`](Self::elicit) can reach the user: the client
    /// declared elicitation, and either the request is 2026-07-28 (answered
    /// in rounds, on any transport) or it belongs to a handshake-era session
    /// with a back-channel (stdio). A handshake-era session over HTTP
    /// (JSON-response mode, no back-channel) cannot be asked. Never
    /// attempt-when-unknown.
    pub fn can_elicit(&self) -> bool {
        !matches!(self.channel, Channel::None)
    }

    /// Ask the user for a flat, primitive-only form (`T` needs
    /// `rmcp::elicit_safe!(T)`). Check [`can_elicit`](Self::can_elicit)
    /// first, and propagate this method's errors with `?`.
    ///
    /// In a multi round-trip call an unanswered question ends the round: the
    /// returned error makes the server answer `input_required`, and the
    /// enhancer runs again from the top on the client's retry, when the same
    /// `elicit` call (by position) returns the answer. So an enhancer must
    /// ask the same questions in the same order for the same input, and must
    /// ask before it calls a mutating command: asking after one ran is
    /// refused (the completed result is returned instead).
    pub async fn elicit<T>(&mut self, message: &str) -> Result<Elicited<T>, CommandError>
    where
        T: ElicitationSafe + DeserializeOwned,
    {
        let schema = ElicitationSchema::from_type::<T>()
            .map_err(|e| CommandError::internal("elicitation schema", e))?;
        self.elicit_with(message, schema).await
    }

    /// [`elicit`](Self::elicit) with a schema built at run time, for a form
    /// whose choices depend on data (a `oneOf` of the user's own records).
    /// `T` must deserialize the form's content; the same ordering rules
    /// apply. The schema may differ between rounds (the data can change);
    /// the question's position may not.
    pub async fn elicit_with<T>(
        &mut self,
        message: &str,
        schema: ElicitationSchema,
    ) -> Result<Elicited<T>, CommandError>
    where
        T: DeserializeOwned,
    {
        // Attempted counts, not just succeeded: a failed mutating call may
        // still have claimed the flow, so no further round could resume.
        let ran_mutating = self.schema.mutating && !matches!(self.state, CallState::NotCalled);
        let params = |message: &str, schema| ElicitRequestParams::FormElicitationParams {
            meta: None,
            message: message.to_owned(),
            requested_schema: schema,
        };
        match &mut self.channel {
            Channel::None => Err(CommandError::Internal(
                "this client cannot be asked for input".into(),
            )),
            Channel::InBand(peer) => {
                if !peer
                    .supported_elicitation_modes()
                    .contains(&ElicitationMode::Form)
                {
                    return Err(CommandError::Internal(
                        "this client cannot be asked for input".into(),
                    ));
                }
                let answer = peer
                    .create_elicitation(params(message, schema))
                    .await
                    .map_err(|e| CommandError::internal("elicitation", e))?;
                let answer = serde_json::to_value(answer)
                    .map_err(|e| CommandError::internal("elicitation answer", e))?;
                parse_answer::<T>(&answer).ok_or_else(|| {
                    CommandError::internal("elicitation", "the answer does not fit the form")
                })
            }
            Channel::Rounds(r) => {
                if ran_mutating {
                    return Err(CommandError::internal(
                        "elicitation",
                        "an enhancer asked for input after its mutating command ran",
                    ));
                }
                let key = format!("q{}", r.asked);
                r.asked += 1;
                if let Some(answer) = r.answers.get(&key) {
                    match parse_answer::<T>(answer) {
                        Some(e) => return Ok(e),
                        // Accepted, but the content does not fit `T`: ask again.
                        None => {
                            r.answers.remove(&key);
                        }
                    }
                }
                if r.pending.is_none() {
                    if r.round >= MAX_ROUNDS {
                        return Err(CommandError::Conflict(
                            "too many rounds of questions; call the tool again".into(),
                        ));
                    }
                    let request = ElicitRequest::new(params(message, schema));
                    r.pending = Some((key, InputRequest::Elicitation(request)));
                }
                Err(CommandError::Internal(AWAITING_INPUT.into()))
            }
        }
    }

    /// Run another read-only command as the same caller, e.g. to offer the
    /// user's own records as choices before asking. Refused for a mutating
    /// command: an enhancer re-runs on every round, so only reads may run
    /// before the last answer is in.
    pub async fn call_read(&self, name: &str, input: Value) -> Result<Value, CommandError> {
        let mutating = self.registry.schema(name).is_none_or(|s| s.mutating);
        if mutating {
            return Err(CommandError::internal(
                "enhancer",
                format!("call_read({name}) needs a registered read-only command"),
            ));
        }
        let cx = Ctx::new(&self.caps)
            .with_request_id(self.request_id.clone())
            .with_identity(self.identity.clone());
        self.registry.call(Surface::Mcp, name, input, &cx).await
    }

    /// The `InputRequiredResult` that ends this round, if the enhancer asked
    /// a question it had no answer for. Seals the answers so far and the new
    /// question's key into the next `requestState`.
    pub(crate) fn input_required(&mut self) -> Result<Option<InputRequiredResult>, CommandError> {
        let Channel::Rounds(r) = &mut self.channel else {
            return Ok(None);
        };
        let Some((key, request)) = r.pending.take() else {
            return Ok(None);
        };
        let state = State {
            v: 1,
            flow: r.flow.clone(),
            round: r.round + 1,
            answers: std::mem::take(&mut r.answers),
            pending: vec![key.clone()],
            exp: r.exp,
        };
        let sealed = r.mrtr.seal(&state, &r.binding)?;
        let requests: InputRequests = [(key, request)].into_iter().collect();
        Ok(Some(InputRequiredResult::new(Some(requests), Some(sealed))))
    }

    /// No standard capability says a host renders apps, so this is true
    /// unless `mcp.disable_apps` is set for a misbehaving host.
    pub fn can_show_app(&self) -> bool {
        self.apps_enabled
    }

    /// Attach a `ui://` app to this result (`_meta.ui.resourceUri`).
    /// Ignored when apps are disabled, so `mcp.disable_apps` holds even for an
    /// enhancer that skips [`Self::can_show_app`].
    pub fn send_app(&mut self, uri: &str) {
        if self.apps_enabled {
            self.app_uri = Some(uri.to_string());
        }
    }

    /// Add a text block after the structured output's own text block.
    pub fn add_text(&mut self, text: impl Into<String>) {
        self.extra_content.push(ContentBlock::text(text));
    }
}

/// An `ElicitResult` JSON as the enhancer sees it; `None` when the accepted
/// content does not parse as `T`.
fn parse_answer<T: DeserializeOwned>(answer: &Value) -> Option<Elicited<T>> {
    let r: ElicitResult = serde_json::from_value(answer.clone()).ok()?;
    match r.action {
        ElicitationAction::Accept => match r.content {
            Some(c) => serde_json::from_value(c).ok().map(Elicited::Accepted),
            None => Some(Elicited::Cancelled),
        },
        ElicitationAction::Decline => Some(Elicited::Declined),
        // Cancel, and any action a later revision adds: not a yes.
        _ => Some(Elicited::Cancelled),
    }
}

/// True for a 2026-07-28 (or later) request, which must use rounds: that
/// revision removed server-to-client requests.
pub(crate) fn uses_rounds(context: &RequestContext<RoleServer>) -> bool {
    context
        .protocol_version()
        .is_some_and(|v| v >= ProtocolVersion::V_2026_07_28)
}

/// The client declared form elicitation (an empty `elicitation` object
/// means form, for backward compatibility).
pub(crate) fn declares_form_elicitation(context: &RequestContext<RoleServer>) -> bool {
    context
        .client_capabilities()
        .and_then(|c| c.elicitation)
        .is_some_and(|e| e.form.is_some() || e.url.is_none())
}

/// The handshake-era channel, unchanged: in band only when the client
/// declared elicitation, the protocol predates 2026-07-28 and the transport
/// has a back-channel. The HTTP mount answers in JSON-response mode, so this
/// means stdio.
pub(crate) fn in_band_channel(context: &RequestContext<RoleServer>) -> Channel {
    let declared = context
        .client_capabilities()
        .is_some_and(|c| c.elicitation.is_some());
    let legacy = context
        .protocol_version()
        .is_some_and(|v| v < ProtocolVersion::V_2026_07_28);
    let over_http = context.extensions.get::<http::request::Parts>().is_some();
    if declared && legacy && !over_http {
        Channel::InBand(context.peer.clone())
    } else {
        Channel::None
    }
}
