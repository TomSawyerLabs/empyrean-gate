//! What an AI agent needs to work on patches, shared by every host: the
//! guide it reads, the tools it is offered, the small edit operations,
//! hiding pictures from what it reads, a frame's numbers, and the flash
//! guard. The playground and the command line
//! reach this through the wasm build (patch-web `agent/`); the gate's own
//! agents call it directly.

pub mod arrange;
pub mod flash;
pub mod guide;
pub mod media;
pub mod ops;
pub mod stats;
pub mod tools;
