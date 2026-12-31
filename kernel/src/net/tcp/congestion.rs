//! The TCP sender's congestion policy: how large a window it may keep in flight
//! and how that window answers acknowledgements, loss and idleness.
//!
//! The TCP core owns sequence numbers, the peer's window, the retransmission
//! timer, and the choice of which range to repair. It reports events here: bytes
//! newly acknowledged, the flight size, the sender's maximum segment size
//! (SMSS), the start, progress, and end of a loss recovery, a retransmission
//! timeout, a handshake that needed a retransmission, and an idle restart. The
//! policy answers with the congestion window and the slow-start threshold, the
//! loss target recovery reduces to.
//!
//! The policy is CUBIC (RFC 9438): after a loss the window falls to 0.7 of the
//! flight and then follows a cubic curve in time back to where the loss was,
//! slowly around it, and faster beyond. Where Reno's line (RFC 5681 section
//! 3.1) is above the curve, over short round trips and small windows, the
//! window follows that. The initial window is RFC 6928's, slow start counts
//! bytes, a recovery without SACK blocks inflates and deflates the window as
//! RFC 6582 section 3.2 says, and after an idle period the restart window of
//! RFC 5681 section 4.1 holds.

/// The most segments by which one acknowledgement opens the window in slow
/// start (RFC 9406 section 4.3, L).
const SLOW_START_LIMIT: u32 = 8;

/// The initial window for `smss` (RFC 6928 section 2, equation 1).
pub(super) fn initial_window(smss: u32) -> u32 {
    let smss = smss.max(1);
    (10 * smss).min((2 * smss).max(14_600))
}

/// A connection's congestion policy and its window. A copy brings them back after a
/// timeout that was in vain.
#[derive(Clone)]
pub(super) struct Controller {
    cwnd: u32,
    ssthresh: u32,
    /// The window at the last loss (RFC 9438's cwnd_prior), and the one the
    /// curve levels off at (W_max). 0 before any.
    prior: u32,
    w_max: u32,
    /// Congestion avoidance since the last loss, once it has begun.
    epoch: Option<Epoch>,
}

#[derive(Clone)]
struct Epoch {
    start_ms: u64,
    /// How long the curve takes to reach `w_max` (K).
    k_ms: u64,
    /// The window Reno would have by now (W_est), in bytes.
    reno: u64,
    /// What `reno` and the window have earned short of a whole byte.
    reno_credit: u64,
    credit: u64,
}

/// The largest number whose cube is at most `n`.
fn cube_root(n: u64) -> u64 {
    let mut root = 0u64;
    for bit in (0..22).rev() {
        let next = root | 1 << bit;
        if next.checked_pow(3).is_some_and(|cube| cube <= n) {
            root = next;
        }
    }
    root
}

/// `C * t^3` of RFC 9438 section 4.2 in bytes, where C is 0.4 segments per
/// second cubed. The time is bounded where the window long has been.
fn cubed(ms: u64, smss: u32) -> u64 {
    let ms = ms.min(200_000);
    ms * ms * ms / 1_000 * (4 * u64::from(smss)) / 10_000_000
}

impl Controller {
    pub fn new() -> Self {
        // Until the handshake gives the SMSS, the window the default 536-byte
        // segment would start with. The threshold starts arbitrarily high
        // (RFC 5681 section 3.1).
        Controller { cwnd: initial_window(536), ssthresh: u32::MAX, prior: 0, w_max: 0, epoch: None }
    }

    /// The handshake set the SMSS: start from the initial window.
    pub fn start(&mut self, smss: u32) {
        self.cwnd = initial_window(smss);
    }

    /// The SYN or SYN+ACK was retransmitted by the timer: data starts from a
    /// one-segment window (RFC 5681 section 3.1).
    pub fn on_handshake_loss(&mut self, smss: u32) {
        self.cwnd = smss.max(1);
    }

    /// Bytes the sender may have in flight.
    pub fn cwnd(&self) -> u32 {
        self.cwnd
    }

    /// The slow-start threshold.
    pub fn ssthresh(&self) -> u32 {
        self.ssthresh
    }

    /// An acknowledgement outside loss recovery newly acknowledged `acked`
    /// data bytes (SYN and FIN excluded), with the smoothed round trip `rtt_ms`.
    pub fn on_ack(&mut self, acked: u32, smss: u32, now_ms: u64, rtt_ms: u64) {
        if acked == 0 {
            return;
        }
        if self.cwnd < self.ssthresh {
            // Slow start counts bytes, since a peer that joins what arrives
            // together acknowledges many segments at once. The limit bounds
            // the burst that answers.
            self.cwnd = self.cwnd.saturating_add(acked.min(SLOW_START_LIMIT * smss));
            return;
        }
        let cwnd = u64::from(self.cwnd);
        let w_max = &mut self.w_max;
        let epoch = self.epoch.get_or_insert_with(|| {
            *w_max = (*w_max).max(cwnd as u32);
            // C * K^3 = w_max - cwnd (equation 2).
            let below = u64::from(*w_max) - cwnd;
            let k_ms = cube_root(below * 10_000_000 / (4 * u64::from(smss)) * 1_000);
            Epoch { start_ms: now_ms, k_ms, reno: cwnd, reno_credit: 0, credit: 0 }
        });
        // Reno's line (section 4.3) rises by 0.529 segments per round trip,
        // which makes up for the smaller fall, until it is where the loss was.
        let (acked, smss_bytes) = (u64::from(acked), u64::from(smss));
        let rise = if epoch.reno < u64::from(self.prior) { 529 } else { 1_000 };
        epoch.reno_credit += acked * smss_bytes * rise;
        epoch.reno += epoch.reno_credit / (cwnd * 1_000);
        epoch.reno_credit %= cwnd * 1_000;
        // The curve (equation 1), one round trip ahead.
        let curve = |ms: u64| match ms.checked_sub(epoch.k_ms) {
            Some(after) => u64::from(self.w_max) + cubed(after, smss),
            None => u64::from(self.w_max).saturating_sub(cubed(epoch.k_ms - ms, smss)),
        };
        let elapsed = now_ms.saturating_sub(epoch.start_ms);
        let grown = if curve(elapsed) < epoch.reno {
            epoch.reno.max(cwnd)
        } else {
            let target = curve(elapsed + rtt_ms).clamp(cwnd, cwnd + cwnd / 2);
            epoch.credit += (target - cwnd) * acked;
            let more = epoch.credit / cwnd;
            epoch.credit %= cwnd;
            cwnd + more
        };
        self.cwnd = u32::try_from(grown).unwrap_or(u32::MAX);
    }

    /// A loss with `flight` data bytes outstanding set the threshold (RFC 9438
    /// section 4.6). A window that did not get back to where the last loss was
    /// leaves room for others (section 4.7).
    fn on_loss(&mut self, flight: u32, smss: u32) {
        let window = self.cwnd.min(flight);
        self.prior = window;
        self.w_max = if window < self.w_max { window / 20 * 17 } else { window };
        self.epoch = None;
        self.ssthresh = (flight / 10 * 7).max(smss.saturating_mul(2));
    }

    /// Fast retransmit began with `flight` data bytes outstanding. `inflate`
    /// says that duplicate acknowledgements stand for what has arrived, and
    /// not SACK blocks.
    pub fn on_enter_recovery(&mut self, flight: u32, smss: u32, inflate: bool) {
        self.on_loss(flight, smss);
        let arrived = if inflate { smss.saturating_mul(3) } else { 0 };
        self.cwnd = self.ssthresh.saturating_add(arrived);
    }

    /// A further duplicate acknowledgement arrived during fast recovery.
    pub fn on_recovery_dupack(&mut self, smss: u32) {
        self.cwnd = self.cwnd.saturating_add(smss);
    }

    /// A partial acknowledgement newly acknowledged `acked` data bytes.
    pub fn on_partial_ack(&mut self, acked: u32, smss: u32) {
        self.cwnd = self.cwnd.saturating_sub(acked);
        if acked >= smss {
            self.cwnd = self.cwnd.saturating_add(smss);
        }
    }

    /// The window of a recovery that SACK blocks guide (`Recovery::window`).
    pub fn set_recovery_window(&mut self, window: u32) {
        self.cwnd = window;
    }

    /// A full acknowledgement ended fast recovery with `flight` data bytes
    /// still outstanding.
    pub fn on_exit_recovery(&mut self, flight: u32, smss: u32) {
        self.cwnd = self.ssthresh.min(flight.max(smss).saturating_add(smss));
    }

    /// The retransmission timer expired with `flight` data bytes outstanding.
    /// `first` is the first expiry for the oldest unacknowledged segment.
    pub fn on_timeout(&mut self, flight: u32, smss: u32, first: bool) {
        if first {
            self.on_loss(flight, smss);
            // The curve starts level where congestion avoidance will
            // (RFC 9438 section 4.8).
            self.w_max = 0;
        }
        // The loss window: one segment (RFC 5681 section 3.1).
        self.cwnd = smss;
    }

    /// The timeout before which the policy was `before` was in vain. When the `whole` flight
    /// of then arrived, the window is as it was. Otherwise only the threshold is, no higher
    /// than the window was, and slow start leads there (RFC 2883 section 5.2) while the rest
    /// goes again.
    pub fn undo_timeout(&mut self, before: Self, whole: bool) {
        *self = if whole {
            Self { cwnd: before.cwnd.max(self.cwnd), ..before }
        } else {
            let ssthresh = before.ssthresh.min(before.cwnd).max(self.ssthresh);
            Self { cwnd: self.cwnd, ssthresh, epoch: None, ..before }
        };
    }

    /// The sender is about to send after an idle period longer than the
    /// retransmission timeout. The curve does not count the time.
    pub fn on_idle_restart(&mut self, smss: u32) {
        self.cwnd = self.cwnd.min(initial_window(smss));
        self.epoch = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMSS: u32 = 1460;

    /// RFC 9438 section 4.2: over a long round trip a window of 1000 segments
    /// that a loss cut to 700 is back after K = (300 / 0.4)^(1/3) = 9.09 s,
    /// where Reno needs 300 round trips, and has 0.4 segments more a second later.
    #[test]
    fn the_window_is_back_at_its_old_size_after_k() {
        let mut cc = Controller::new();
        cc.start(SMSS);
        cc.cwnd = 1000 * SMSS;
        cc.on_enter_recovery(1000 * SMSS, SMSS, false);
        cc.on_exit_recovery(1000 * SMSS, SMSS);
        assert_eq!(cc.cwnd() / SMSS, 700);
        let segments_at = |cc: &mut Controller, from: u64, to: u64| {
            for now in (from..to).step_by(100) {
                cc.on_ack(cc.cwnd(), SMSS, now, 100);
            }
            cc.cwnd() as f64 / f64::from(SMSS)
        };
        let half = segments_at(&mut cc, 0, 4_600);
        assert!((960.0..967.0).contains(&half), "0.4 * 4.5^3 = 36 below it halfway, not {half}");
        let back = segments_at(&mut cc, 4_600, 9_100);
        assert!((999.0..1000.1).contains(&back), "back at the old size, not {back}");
        let beyond = segments_at(&mut cc, 9_100, 14_100);
        assert!((1045.0..1052.0).contains(&beyond), "0.4 * 5^3 = 50 more, not {beyond}");
    }

    #[test]
    fn cube_roots() {
        for n in [0, 1, 7, 8, 26, 27, 999_999_999, 1_000_000_000, u64::MAX] {
            let root = u128::from(cube_root(n));
            assert!(root.pow(3) <= u128::from(n) && (root + 1).pow(3) > u128::from(n), "{n}: {root}");
        }
    }
}
