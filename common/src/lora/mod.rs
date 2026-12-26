//! LoRa range test over E220-900T22S USB dongles: the packets, picking them
//! out of the serial byte stream, the state of a run, its clock, CSV logs and
//! screen, and text messages typed on the Tab5 Keyboard.
//!
//! The wire and CSV formats are written up in Japanese in the parent
//! project's `docs/protocol.md` and `docs/log-format.md`; keep them in step.

pub mod chat;
pub mod clock;
pub mod csv;
pub mod e220;
pub mod frame;
pub mod input;
pub mod link;
pub mod range;
pub mod romaji;
pub mod screen;
