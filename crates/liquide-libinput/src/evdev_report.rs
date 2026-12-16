//! Normalize one device's evdev report without opening any device.
//! A caller must rebuild held keys/buttons after an overrun before resuming.

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_REL: u16 = 2;
const SYN_REPORT: u16 = 0;
const SYN_DROPPED: u16 = 3;
const KEY_LIMIT: usize = 128;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum KeyValue {
    Released,
    Pressed,
    Repeated,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct KeyChange {
    pub code: u16,
    pub value: KeyValue,
}

/// Relative axes and wheel units are per report. Wheel units are 120/detent.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct InputReport {
    pub dx: i32,
    pub dy: i32,
    pub wheel_x: i32,
    pub wheel_y: i32,
    pub keys: Vec<KeyChange>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReportResult {
    Report(InputReport),
    /// Reconcile held keys/buttons for this device from the kernel before rearming.
    ResyncRequired,
}

#[derive(Default)]
pub struct ReportAssembler {
    pending: InputReport,
    hi_x: Option<i32>,
    hi_y: Option<i32>,
    sync: Sync,
}

#[derive(Default, PartialEq, Eq)]
enum Sync {
    #[default]
    Normal,
    Drain,
    NeedSnapshot,
}

impl ReportAssembler {
    /// Resume after the input backend obtained and reconciled a complete device snapshot.
    pub fn resume_after_snapshot(&mut self) {
        if self.sync == Sync::NeedSnapshot {
            self.sync = Sync::Normal;
        }
    }

    fn discard_until_boundary(&mut self) {
        self.pending = InputReport::default();
        self.hi_x = None;
        self.hi_y = None;
        self.sync = Sync::Drain;
    }

    /// Accept one decoded kernel input event. One assembler is required per device.
    pub fn push(&mut self, kind: u16, code: u16, value: i32) -> Option<ReportResult> {
        if kind == EV_SYN && code == SYN_DROPPED {
            self.discard_until_boundary();
            return None;
        }
        if self.sync != Sync::Normal {
            if self.sync == Sync::Drain && kind == EV_SYN && code == SYN_REPORT {
                self.sync = Sync::NeedSnapshot;
                return Some(ReportResult::ResyncRequired);
            }
            return None;
        }
        match (kind, code) {
            (EV_SYN, SYN_REPORT) => {
                let mut report = std::mem::take(&mut self.pending);
                if let Some(value) = self.hi_x.take() {
                    report.wheel_x = value;
                }
                if let Some(value) = self.hi_y.take() {
                    report.wheel_y = value;
                }
                if report != InputReport::default() {
                    return Some(ReportResult::Report(report));
                }
            }
            (EV_KEY, _) => {
                let value = match value {
                    0 => KeyValue::Released,
                    1 => KeyValue::Pressed,
                    2 => KeyValue::Repeated,
                    _ => return None,
                };
                if self.pending.keys.len() >= KEY_LIMIT {
                    self.discard_until_boundary();
                } else {
                    self.pending.keys.push(KeyChange { code, value });
                }
            }
            (EV_REL, 0) => self.pending.dx = self.pending.dx.saturating_add(value),
            (EV_REL, 1) => self.pending.dy = self.pending.dy.saturating_add(value),
            (EV_REL, 6) => self.pending.wheel_x = self.pending.wheel_x.saturating_add(value.saturating_mul(120)),
            (EV_REL, 8) => self.pending.wheel_y = self.pending.wheel_y.saturating_add(value.saturating_mul(120)),
            (EV_REL, 11) => self.hi_y = Some(self.hi_y.unwrap_or(0).saturating_add(value)),
            (EV_REL, 12) => self.hi_x = Some(self.hi_x.unwrap_or(0).saturating_add(value)),
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_relative_motion_and_prefers_hires_scroll_without_double_counting() {
        let mut input = ReportAssembler::default();
        for (code, value) in [(0, 3), (0, 4), (1, -2), (8, 1), (11, 80), (11, 20), (6, -1)] {
            assert_eq!(input.push(EV_REL, code, value), None);
        }
        assert_eq!(
            input.push(EV_SYN, SYN_REPORT, 0),
            Some(ReportResult::Report(InputReport { dx: 7, dy: -2, wheel_x: -120, wheel_y: 100, keys: vec![] }))
        );
        assert_eq!(input.push(EV_SYN, SYN_REPORT, 0), None);
    }

    #[test]
    fn drops_partial_overrun_report_and_waits_for_explicit_reconciliation() {
        let mut input = ReportAssembler::default();
        input.push(EV_KEY, 30, 1);
        input.push(EV_SYN, SYN_DROPPED, 0);
        input.push(EV_KEY, 30, 0);
        assert_eq!(input.push(EV_SYN, SYN_REPORT, 0), Some(ReportResult::ResyncRequired));
        assert_eq!(input.push(EV_REL, 0, 100), None);
        assert_eq!(input.push(EV_SYN, SYN_REPORT, 0), None);
        input.resume_after_snapshot();
        input.push(EV_KEY, 30, 1);
        input.push(EV_KEY, 30, 2);
        input.push(EV_KEY, 30, 0);
        let Some(ReportResult::Report(report)) = input.push(EV_SYN, SYN_REPORT, 0) else { panic!("missing report") };
        assert_eq!(report.dx, 0);
        assert_eq!(report.keys.iter().map(|key| key.value).collect::<Vec<_>>(),
            [KeyValue::Pressed, KeyValue::Repeated, KeyValue::Released]);
    }

    #[test]
    fn bounds_a_malformed_stream_without_a_report_boundary() {
        let mut input = ReportAssembler::default();
        for _ in 0..=KEY_LIMIT {
            input.push(EV_KEY, 30, 1);
        }
        assert_eq!(input.push(EV_SYN, SYN_REPORT, 0), Some(ReportResult::ResyncRequired));
    }
}
