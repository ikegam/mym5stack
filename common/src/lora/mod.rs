//! LoRa range test over E220-900T22S USB dongles: the packets, picking them
//! out of the serial byte stream, the state of a run, and its screen.
//!
//! The wire format is written up in Japanese in the parent project's
//! `docs/protocol.md`; keep both in step.

pub mod e220;
pub mod frame;
pub mod range;
pub mod screen;
