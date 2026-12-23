//! A host restarting because Windows switched or ended its console session mid-stream.
//!
//! The host runs in the PC's console session. Some things a player does on the stream make
//! Windows move the console to another session: signing in on the lock screen through "I forgot
//! my PIN" (a temporary session, then back to their own), or signing in as another user. Signing
//! out ends the session. Either way the Rubylight service stops the host and starts the next one
//! in the new session. The stream cannot outlive that process, and the game it ran usually ends
//! with the old session.
//!
//! A client that sends [`LAUNCH_PARAMETER`]`=1` at `/launch` and `/resume` is told so with the
//! 0x0109 termination reason [`TERMINATION`] instead of the host's ordinary "the host closed the
//! stream" (0x80030023): it then reconnects once the new host answers and starts the stream's
//! game again, as Windows ended it, not the player. A client that does not send it hears the
//! ordinary reason, which stock Moonlight closes on quietly.

/// `/launch` and `/resume` opt-in query parameter (`rlSessionSwitch=1`).
pub const LAUNCH_PARAMETER: &str = "rlSessionSwitch";

/// The 0x0109 termination reason, big-endian on the wire like the host's other HRESULTs.
pub const TERMINATION: u32 = 0x8003_0124;
