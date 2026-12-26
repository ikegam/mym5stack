//! LoRa range test over E220-900T22S USB dongles: the packets, picking them
//! out of the serial byte stream, the state of a run, its clock, CSV logs and
//! screen, text messages typed on the Tab5 Keyboard, and a throughput test.
//!
//! The wire and CSV formats are written up in Japanese in the parent
//! project's `docs/protocol.md` and `docs/log-format.md`; keep them in step.

pub mod bench;
pub mod chat;
pub mod clock;
pub mod csv;
pub mod input;
pub mod link;
pub mod range;
pub mod romaji;
pub mod screen;

/// The modem driver, which also has the packets.
pub use ::e220;
pub use ::e220::protocol as frame;
