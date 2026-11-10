//! Two feet on one sustain pedal: the player's and a playing song's.
//!
//! A song sends its own pedal (CC64) on the channel the player plays on:
//! the file's, an auto-pedal's, and a lift each time it pauses, seeks,
//! wraps or ends. Sent on as they are, the song's lift would let go of the
//! notes the player's foot holds, and the player's lift of the song's. So
//! the rack hears one pedal a channel, as deep as the deeper foot: it comes
//! up only when both are up.

use kontra_host::rack::Event;

/// Where each foot has the pedal, by channel, and what the rack last heard.
#[derive(Debug)]
pub struct Pedals {
    player: [u8; 16],
    song: [u8; 16],
    heard: [u8; 16],
    /// The block's events as they are merged; swapped with the block's.
    merged: Vec<(u32, Event)>,
}

impl Default for Pedals {
    fn default() -> Self {
        Self::new(0)
    }
}

/// The channel and value of a sustain pedal message.
fn pedal(e: &Event) -> Option<(u8, u8)> {
    match crate::record::message(e)?.1 {
        [status, 64, value] if status & 0xF0 == 0xB0 => Some((status & 15, value)),
        _ => None,
    }
}

impl Pedals {
    /// For blocks of up to `events` events.
    #[must_use]
    pub fn new(events: usize) -> Self {
        Self {
            player: [0; 16],
            song: [0; 16],
            heard: [0; 16],
            merged: Vec::with_capacity(events),
        }
    }

    /// On the audio thread: `events` holds the player's events this block
    /// (the first `played` of them), then the song's, each in time order.
    /// Leaves them in one time order, the player's first on a frame, with
    /// each pedal message as deep as the deeper foot; one that moves
    /// nothing (the song lifting under the player's foot) is dropped.
    pub fn merge(&mut self, events: &mut Vec<(u32, Event)>, played: usize) {
        let played = played.min(events.len());
        self.merged.clear();
        let (mut p, mut s) = (0, played);
        loop {
            let player = events.get(p).filter(|_| p < played);
            let song = events.get(s);
            let (&(at, e), mine) = match (player, song) {
                (Some(a), Some(b)) if a.0 <= b.0 => (a, true),
                (Some(a), None) => (a, true),
                (_, Some(b)) => (b, false),
                (None, None) => break,
            };
            if mine {
                p += 1;
            } else {
                s += 1;
            }
            let e = match pedal(&e) {
                Some((channel, value)) => {
                    let c = usize::from(channel);
                    let (foot, other) = if mine {
                        (&mut self.player, &self.song)
                    } else {
                        (&mut self.song, &self.player)
                    };
                    if let Some(f) = foot.get_mut(c) {
                        *f = value;
                    }
                    let other = other.get(c).copied().unwrap_or(0);
                    let deep = value.max(other);
                    let Some(heard) = self.heard.get_mut(c) else {
                        continue;
                    };
                    // The other foot holds it where it is: nothing moves.
                    if other > 0 && other >= value && deep == *heard {
                        continue;
                    }
                    *heard = deep;
                    if deep == value {
                        e
                    } else {
                        Event::midi1(0xB0 | channel, 64, deep)
                    }
                }
                None => e,
            };
            if self.merged.len() < self.merged.capacity() {
                self.merged.push((at, e));
            }
        }
        std::mem::swap(events, &mut self.merged);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cc(channel: u8, value: u8) -> Event {
        Event::midi1(0xB0 | channel, 64, value)
    }

    fn merged(p: &mut Pedals, player: &[(u32, Event)], song: &[(u32, Event)]) -> Vec<(u32, Event)> {
        let mut events = Vec::with_capacity(16);
        events.extend(player.iter().chain(song).copied());
        p.merge(&mut events, player.len());
        events
    }

    /// The song lifting its pedal (a harmony change, a pause, a practice
    /// wait) does not let go of what the player's foot holds.
    #[test]
    fn the_songs_lift_leaves_the_players_pedal_down() {
        let mut p = Pedals::new(16);
        assert_eq!(merged(&mut p, &[(5, cc(0, 127))], &[]), [(5, cc(0, 127))]);
        // The song lifts, presses and lifts again: nothing moves.
        assert_eq!(merged(&mut p, &[], &[(0, cc(0, 0))]), []);
        assert_eq!(merged(&mut p, &[], &[(0, cc(0, 127)), (9, cc(0, 0))]), []);
        // The player lifts: up, the song's being up too.
        assert_eq!(merged(&mut p, &[(3, cc(0, 0))], &[]), [(3, cc(0, 0))]);
    }

    /// And the player's lift leaves the song's pedal down; the pedal is as
    /// deep as the deeper foot, a half pedal under a full one.
    #[test]
    fn the_pedal_is_as_deep_as_the_deeper_foot() {
        let mut p = Pedals::new(16);
        assert_eq!(merged(&mut p, &[], &[(0, cc(0, 127))]), [(0, cc(0, 127))]);
        assert_eq!(merged(&mut p, &[(1, cc(0, 80)), (2, cc(0, 0))], &[]), []);
        // The song comes up to a half-pedalling player.
        assert_eq!(merged(&mut p, &[(0, cc(0, 80))], &[]), []);
        assert_eq!(merged(&mut p, &[], &[(4, cc(0, 0))]), [(4, cc(0, 80))]);
        assert_eq!(merged(&mut p, &[(6, cc(0, 0))], &[]), [(6, cc(0, 0))]);
        // Another channel's pedal is its own.
        assert_eq!(
            merged(&mut p, &[(0, cc(0, 127))], &[(0, cc(1, 0))]).len(),
            2
        );
    }

    /// Everything else passes, in time order, the player's first on a frame.
    #[test]
    fn other_events_pass_in_time_order() {
        let mut p = Pedals::new(16);
        let (a, b, c) = (cc(2, 1), Event::midi1(0xB0, 1, 9), Event::midi1(0xB0, 7, 9));
        assert_eq!(
            merged(&mut p, &[(4, b), (8, a)], &[(0, c), (4, c), (9, b)]),
            [(0, c), (4, b), (4, c), (8, a), (9, b)]
        );
    }
}
