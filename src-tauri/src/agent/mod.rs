//! The gate's own AI patch agents (plans/live-patches-and-ai.md, part C).
//! The crew tells an agent what to change; it works in this backend with
//! the same patch tools the playground and the command line offer, on the
//! gate's library and on what is on air.
//!
//! - `model`: the seam to a language model; `anthropic`: the one backend
//!   (Claude, raw HTTP); `sse`: its stream, put back together.
//! - `tools`: the tools and what they need from the gate (`Host`); `gate`:
//!   that host on the running app.
//! - `run`: the loop; `session`: the crew's sessions, and the policy on
//!   what an agent may change (forks, claims, undo, caps).
//! - `key`: the API key, kept out of the config so it never travels.

pub mod anthropic;
pub mod gate;
pub mod key;
pub mod model;
pub mod run;
pub mod session;
pub mod sse;
pub mod tools;
