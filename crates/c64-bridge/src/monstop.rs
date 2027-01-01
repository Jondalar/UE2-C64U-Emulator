//! The monitor's stop in a free run (S23 §3).
//!
//! `until`, `ret`, `n` and `step` do not run the C64 on a path of their own: the machine runs on as it always does,
//! firmware and C64 together, and the bridge holds the 6510 where the monitor asked — at an address, after a number
//! of instructions, or after a number of cycles. Everything a normal run does (the cartridge's hints, the UCI's wait,
//! the SID tap, the REU's DMA on lent DDR, the rings) therefore happens in the run to the stop too.
//!
//! The hold is the one `C64_STOP` gives: `Hold::Cpu`, the 6510 stands and the VIC, the CIAs, the SID and drive 8 run
//! on. It comes at the instruction boundary itself, not when somebody next looks, so the PC is the asked one. The
//! monitor then writes `C64_STOP` as the firmware would, which takes the stop over, and clears this one.
//!
//! S50: a scenario's `the CPU reaches $X` arms the same stop with [`Trx64Backend::monitor_run_standing`]: at the hit
//! the whole C64 stands (no chip runs, as in the pause) until [`Trx64Backend::monitor_clear`], which lets it run on
//! from the cycle it stood at.

use super::Trx64Backend;

/// Where the monitor wants the 6510 held in a free run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonitorStop {
    /// At the boundary of the instruction at this address, before it runs.
    Pc(u16),
    /// After this many instructions.
    Insns(u64),
    /// After this many cycles, at the next instruction boundary.
    Cycles(u64),
}

/// Where the 6510 stood when the stop took hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonitorHit {
    pub pc: u16,
    /// The C64's cycle at the stop. Under the hold the chips run on, so the clock moves past it; under a standing stop
    /// (S50) it stays.
    pub cycle: u64,
    /// Instructions retired since the stop was armed.
    pub insns: u64,
}

/// The armed stop and, once it took hold, where.
#[derive(Default)]
pub(crate) struct MonState {
    stop: Option<MonitorStop>,
    /// For [`MonitorStop::Pc`]: the exec table with that one address, merged into the run's (`dbg_exec_table`).
    pub(crate) exec: Option<Box<[u8; 0x1_0000]>>,
    /// `instructions_retired` and the cycle when it was armed.
    from: (u64, u64),
    hit: Option<MonitorHit>,
    /// S50: at the hit the whole C64 stands, not only the 6510.
    stand: bool,
}

impl Trx64Backend {
    /// Arm `stop` for the runs from here on. A stop that held before is released, so the machine runs again.
    pub fn monitor_run(&mut self, stop: MonitorStop) {
        let exec = match stop {
            MonitorStop::Pc(pc) => {
                let mut t = Box::new([0u8; 0x1_0000]);
                t[usize::from(pc)] = 1;
                Some(t)
            }
            _ => None,
        };
        self.mon = MonState {
            stop: Some(stop),
            exec,
            from: (self.m.instructions_retired, self.m.c64_core.clk),
            hit: None,
            stand: false,
        };
        self.follow_stop();
    }

    /// S50: [`Self::monitor_run`], and at the hit the whole C64 stands — the VIC, the CIAs, the SID and the drives as
    /// well — until [`Self::monitor_clear`], so a scenario reads the machine at the cycle the stop took hold.
    pub fn monitor_run_standing(&mut self, stop: MonitorStop) {
        self.monitor_run(stop);
        self.mon.stand = true;
    }

    /// Where the armed stop took hold, if it did.
    pub fn monitor_hit(&self) -> Option<MonitorHit> {
        self.mon.hit
    }

    /// Take the stop away, held or not: the 6510 runs unless something else holds it (`C64_STOP`, the reset).
    pub fn monitor_clear(&mut self) {
        let stood = self.mon_stands();
        self.mon = MonState::default();
        self.follow_stop();
        // S50: the C64 stood while the emulator's clock ran on to the end of the slice; it continues from its cycle.
        if stood {
            self.reanchor();
        }
    }

    /// S50: a standing stop took hold, so no C64 cycle runs.
    pub(crate) fn mon_stands(&self) -> bool {
        self.mon.stand && self.mon.hit.is_some()
    }

    /// The monitor's stop holds the 6510.
    pub(crate) fn mon_held(&self) -> bool {
        self.mon.hit.is_some()
    }

    /// A run looks for the stop's address: it needs the exec table, so it takes the watched path.
    pub(crate) fn mon_watching(&self) -> bool {
        self.mon.exec.is_some() && self.mon.hit.is_none()
    }

    /// The instruction cap of the next run: what is left of [`MonitorStop::Insns`], else none.
    pub(crate) fn mon_cap(&self) -> u64 {
        match (self.mon.stop, self.mon.hit) {
            (Some(MonitorStop::Insns(n)), None) => n.saturating_sub(self.m.instructions_retired - self.mon.from.0),
            _ => u64::MAX,
        }
    }

    /// The cycle the next run may reach: `target`, or sooner where [`MonitorStop::Cycles`] ends.
    pub(crate) fn mon_target(&self, target: u64) -> u64 {
        match (self.mon.stop, self.mon.hit) {
            (Some(MonitorStop::Cycles(n)), None) => {
                target.min(self.mon.from.1.saturating_add(n).max(self.m.c64_core.clk + 1))
            }
            _ => target,
        }
    }

    /// After a run: hold the 6510 if the stop is reached. The runs end at the boundary the stop names (the exec
    /// table, the cap, the cycle target), so the machine stands where the monitor asked.
    pub(crate) fn mon_check(&mut self) {
        let Some(stop) = self.mon.stop.filter(|_| self.mon.hit.is_none()) else { return };
        let (pc, clk) = (self.m.c64_core.reg_pc, self.m.c64_core.clk);
        let insns = self.m.instructions_retired - self.mon.from.0;
        let reached = match stop {
            MonitorStop::Pc(at) => pc == at,
            MonitorStop::Insns(n) => insns >= n,
            MonitorStop::Cycles(n) => clk >= self.mon.from.1.saturating_add(n),
        };
        if reached {
            self.mon.hit = Some(MonitorHit { pc, cycle: clk, insns });
            self.follow_stop();
        }
    }

    /// The stop the 6510 runs under: `C64_STOP` or the monitor's, with what `set_stopped` does for either.
    pub(crate) fn follow_stop(&mut self) {
        self.apply_hold();
        let stopped = self.stopped || self.mon_held();
        // W4-DRIVE: drive A may stop with the C64.
        for d in &mut self.drives {
            d.update(&mut self.m, stopped, self.reset_held);
        }
    }
}
