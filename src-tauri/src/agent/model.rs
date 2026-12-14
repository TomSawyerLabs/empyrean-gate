//! The seam between the agent loop and a language model: send the
//! conversation and the tools, stream back what it writes, return the whole
//! turn. `AnthropicMessages` (`anthropic.rs`) is the one backend; the loop's
//! tests use a scripted fake.
//!
//! Messages and content blocks stay `serde_json::Value`s end to end: a turn's
//! blocks go back to the model exactly as they came (thinking blocks are
//! checked against the conversation that produced them), so nothing here
//! parses them into types that could drop a field.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// How hard the model thinks: `low` for a knob tweak, `medium` for building
/// a patch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    #[default]
    Medium,
    High,
}

impl Effort {
    pub fn as_str(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
        }
    }
}

pub struct Request<'a> {
    /// Stays byte-identical across a conversation (it is cached).
    pub system: &'a str,
    /// Tool definitions in the API's shape (`name`, `description`,
    /// `input_schema`).
    pub tools: &'a [Value],
    /// The conversation so far, append-only.
    pub messages: &'a [Value],
    pub effort: Effort,
}

/// What arrives while a turn streams, for the operator's panel.
#[derive(Debug, Clone, PartialEq)]
pub enum Event<'a> {
    /// Words of the reply.
    Text(&'a str),
    /// A progress note between tool calls (what it found, what it does next).
    Note(&'a str),
    /// It started a tool call.
    Tool(&'a str),
}

/// Why a turn ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    EndTurn,
    ToolUse,
    /// Cut off: a tool call in it may be incomplete, so none of them run.
    MaxTokens,
    /// Declined (by every model in the fallback chain). Partial output is
    /// discarded, not treated as an answer.
    Refusal { category: Option<String> },
    /// The API paused a long turn; send the conversation again to go on.
    PauseTurn,
    Other(String),
}

/// Tokens of one request or a running total.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_write: u64,
    pub cache_read: u64,
}

impl Usage {
    pub fn add(&mut self, other: Usage) {
        self.input += other.input;
        self.output += other.output;
        self.cache_write += other.cache_write;
        self.cache_read += other.cache_read;
    }

    /// What it cost in US dollars at Claude Opus 5.5's prices ($4 in, $20
    /// out, $5 cache write (5 minutes), $0.20 cache read, per million). A
    /// turn served by a fallback model is priced the same: close enough for
    /// a cap.
    pub fn usd(&self) -> f64 {
        (self.input as f64 * 4.0 + self.output as f64 * 20.0 + self.cache_write as f64 * 5.0 + self.cache_read as f64 * 0.2)
            / 1_000_000.0
    }
}

/// One whole turn from the model.
#[derive(Debug, Clone)]
pub struct Response {
    /// The assistant message's content blocks, ready to append as they are.
    pub content: Vec<Value>,
    pub stop: Stop,
    pub usage: Usage,
    /// The model that wrote it (a fallback model after a decline).
    pub model: String,
    /// Tool calls whose input was not a JSON object, by tool_use id, with the
    /// text that arrived: they are answered with an `INVALID_JSON` error
    /// instead of running. (Their block's `input` is `{}`.)
    pub invalid_inputs: HashMap<String, String>,
}

/// A model the loop can talk to.
pub trait AgentModel: Send + Sync {
    fn send<'a>(
        &'a self,
        request: Request<'a>,
        on: &'a (dyn Fn(Event<'_>) + Send + Sync),
    ) -> BoxFuture<'a, Result<Response, String>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_prices_cache_reads_far_below_input() {
        let fresh = Usage { input: 1_000_000, ..Default::default() };
        let cached = Usage { cache_read: 1_000_000, ..Default::default() };
        assert_eq!(fresh.usd(), 4.0);
        assert!((cached.usd() - 0.2).abs() < 1e-9);
    }
}
