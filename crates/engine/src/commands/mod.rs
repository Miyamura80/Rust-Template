//! The typed command contract.
//!
//! A [`Command`] is the unit of backend logic, the Rust twin of MCP-Template's
//! `@service`. It declares a typed `Input` and `Output`; both derive
//! [`schemars::JsonSchema`], so every transport gets a JSON Schema for free:
//! the HTTP `GET /api/v1/commands` endpoint, the MCP `tools/list`
//! `inputSchema`/`outputSchema`, and the generated tool docs all read it.
//!
//! Commands **self-register** at link time via [`inventory`]: a new command file
//! that ends in `register_command!(MyCommand);` appears in
//! [`CommandRegistry::new`] with no hand-edited registration list.
//!
//! ```ignore
//! #[derive(Default)]
//! pub struct Greet;
//!
//! #[derive(Deserialize, JsonSchema)]
//! pub struct GreetInput { pub name: String }
//!
//! #[derive(Serialize, JsonSchema)]
//! pub struct GreetOutput { pub message: String }
//!
//! #[async_trait]
//! impl Command for Greet {
//!     type Input = GreetInput;
//!     type Output = GreetOutput;
//!     fn name(&self) -> &'static str { "greet" }
//!     fn description(&self) -> &'static str { "Greet a user by name" }
//!     async fn run(&self, i: GreetInput, _cx: &Ctx<'_>) -> Result<GreetOutput, CommandError> {
//!         Ok(GreetOutput { message: format!("Hello, {}!", i.name) })
//!     }
//! }
//! register_command!(Greet);
//! ```

use crate::context::Ctx;
pub use crate::error::CommandError;
use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;

mod api_keys;
mod ask;
mod config;
mod doctor;
mod greet;
mod notes;
mod ping;
mod registry;

pub use registry::{CommandRegistry, CommandSchema};

// ---------------------------------------------------------------------------
// Per-transport visibility
// ---------------------------------------------------------------------------

/// Which transports may invoke a command. A CLI-only utility (one that writes
/// local files, say) stays off the network-facing HTTP and MCP surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Expose {
    pub cli: bool,
    pub api: bool,
    pub mcp: bool,
}

impl Expose {
    pub const fn all() -> Self {
        Self {
            cli: true,
            api: true,
            mcp: true,
        }
    }
    pub const fn cli_only() -> Self {
        Self {
            cli: true,
            api: false,
            mcp: false,
        }
    }
    /// Everywhere except MCP (utility commands an LLM should not call).
    pub const fn no_mcp() -> Self {
        Self {
            cli: true,
            api: true,
            mcp: false,
        }
    }
}

impl Default for Expose {
    fn default() -> Self {
        Self::all()
    }
}

// ---------------------------------------------------------------------------
// Risk
// ---------------------------------------------------------------------------

/// How much harm a call can do, coarsest first.
///
/// - `read`: no side effects.
/// - `write`: changes state the user can see and undo (a draft, a label).
/// - `dangerous`: hard or impossible to undo, or reaches other people
///   (sending mail, deleting, revoking).
///
/// Transports use it for MCP tool annotations (`readOnlyHint`,
/// `destructiveHint`) and the `?dangerous_tools=false` filter on `/mcp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Risk {
    Read,
    Write,
    Dangerous,
}

// ---------------------------------------------------------------------------
// The typed Command trait
// ---------------------------------------------------------------------------

/// A unit of backend logic with a typed input/output contract.
#[async_trait]
pub trait Command: Send + Sync + 'static {
    type Input: DeserializeOwned + JsonSchema + Send;
    type Output: Serialize + JsonSchema + Send;

    /// Stable snake_case name: the CLI argument, the HTTP path segment and the
    /// MCP tool name. Must match `[a-z0-9_]+` (MCP hosts rewrite other chars).
    fn name(&self) -> &'static str;

    /// What the command does, written for the model that will read it in
    /// `tools/list`. The registry rejects an empty description.
    fn description(&self) -> &'static str;

    /// Per-transport visibility. Defaults to everywhere.
    fn expose(&self) -> Expose {
        Expose::all()
    }

    /// Whether the command has side effects (create, charge, send). Mutating
    /// commands require an `Idempotency-Key` on the HTTP API, and the response
    /// is replayed on retries.
    fn mutating(&self) -> bool {
        false
    }

    /// Defaults to `write` for mutating commands and `read` otherwise.
    /// `dangerous` implies mutating; `read` with `mutating() == true` is a
    /// contradiction the registry refuses at startup.
    fn risk(&self) -> Risk {
        if self.mutating() {
            Risk::Write
        } else {
            Risk::Read
        }
    }

    async fn run(&self, input: Self::Input, cx: &Ctx<'_>) -> Result<Self::Output, CommandError>;
}

// ---------------------------------------------------------------------------
// Type erasure: object-safe inner trait doing Value <-> typed conversion
// ---------------------------------------------------------------------------

/// Object-safe form of [`Command`]. Callers never implement this directly; it
/// is blanket-implemented for every `Command` and stored in the registry.
#[async_trait]
pub trait ErasedCommand: Send + Sync {
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn expose(&self) -> Expose;
    fn mutating(&self) -> bool;
    fn risk(&self) -> Risk;
    fn input_schema(&self) -> Value;
    fn output_schema(&self) -> Value;
    async fn run_json(&self, input: Value, cx: &Ctx<'_>) -> Result<Value, CommandError>;
}

#[async_trait]
impl<C: Command> ErasedCommand for C {
    fn name(&self) -> &'static str {
        Command::name(self)
    }
    fn description(&self) -> &'static str {
        Command::description(self)
    }
    fn expose(&self) -> Expose {
        Command::expose(self)
    }
    fn mutating(&self) -> bool {
        Command::mutating(self)
    }
    fn risk(&self) -> Risk {
        Command::risk(self)
    }
    fn input_schema(&self) -> Value {
        serde_json::to_value(schemars::schema_for!(C::Input)).unwrap_or(Value::Null)
    }
    fn output_schema(&self) -> Value {
        serde_json::to_value(schemars::schema_for!(C::Output)).unwrap_or(Value::Null)
    }
    async fn run_json(&self, input: Value, cx: &Ctx<'_>) -> Result<Value, CommandError> {
        // An absent body is treated as an empty object so commands with no
        // required fields (e.g. `ping`) can be called with `{}` or nothing.
        let input = if input.is_null() {
            Value::Object(Default::default())
        } else {
            input
        };
        let typed: C::Input =
            serde_json::from_value(input).map_err(|e| CommandError::InvalidInput(e.to_string()))?;
        let out = Command::run(self, typed, cx).await?;
        serde_json::to_value(out).map_err(|e| CommandError::internal("serializing output", e))
    }
}

// ---------------------------------------------------------------------------
// Link-time self-registration (inventory)
// ---------------------------------------------------------------------------

/// One collected registration entry. Each `register_command!` submits one.
pub struct CommandRegistration {
    pub make: fn() -> Box<dyn ErasedCommand>,
}

inventory::collect!(CommandRegistration);

/// Register a `Command` type so it self-installs into `CommandRegistry::new`.
/// The type must implement `Default`.
#[macro_export]
macro_rules! register_command {
    ($ty:ty) => {
        inventory::submit! {
            $crate::commands::CommandRegistration {
                make: || ::std::boxed::Box::new(<$ty as ::std::default::Default>::default()),
            }
        }
    };
}
