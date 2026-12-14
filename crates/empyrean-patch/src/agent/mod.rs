//! What an AI agent needs to work on patches, shared by every host: the
//! guide it reads, the tools it is offered, the small edit operations, and
//! hiding pictures from what it reads. The playground and the command line
//! reach this through the wasm build (patch-web `agent/`); the gate's own
//! agents call it directly.

pub mod arrange;
pub mod guide;
pub mod media;
pub mod ops;
pub mod tools;
