//! Normalize one device's evdev report without opening any device.
//! A caller must rebuild held keys/buttons after an overrun before resuming.

use std::collections::{BTreeMap, BTreeSet};

pub mod dispatch;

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
            (EV_REL, 6) => {
                self.pending.wheel_x = self
                    .pending
                    .wheel_x
                    .saturating_add(value.saturating_mul(120))
            }
            (EV_REL, 8) => {
                self.pending.wheel_y = self
                    .pending
                    .wheel_y
                    .saturating_add(value.saturating_mul(120))
            }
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
            Some(ReportResult::Report(InputReport {
                dx: 7,
                dy: -2,
                wheel_x: -120,
                wheel_y: 100,
                keys: vec![]
            }))
        );
        assert_eq!(input.push(EV_SYN, SYN_REPORT, 0), None);
    }

    #[test]
    fn drops_partial_overrun_report_and_waits_for_explicit_reconciliation() {
        let mut input = ReportAssembler::default();
        input.push(EV_KEY, 30, 1);
        input.push(EV_SYN, SYN_DROPPED, 0);
        input.push(EV_KEY, 30, 0);
        assert_eq!(
            input.push(EV_SYN, SYN_REPORT, 0),
            Some(ReportResult::ResyncRequired)
        );
        assert_eq!(input.push(EV_REL, 0, 100), None);
        assert_eq!(input.push(EV_SYN, SYN_REPORT, 0), None);
        input.resume_after_snapshot();
        input.push(EV_KEY, 30, 1);
        input.push(EV_KEY, 30, 2);
        input.push(EV_KEY, 30, 0);
        let Some(ReportResult::Report(report)) = input.push(EV_SYN, SYN_REPORT, 0) else {
            panic!("missing report")
        };
        assert_eq!(report.dx, 0);
        assert_eq!(
            report.keys.iter().map(|key| key.value).collect::<Vec<_>>(),
            [KeyValue::Pressed, KeyValue::Repeated, KeyValue::Released]
        );
    }

    #[test]
    fn bounds_a_malformed_stream_without_a_report_boundary() {
        let mut input = ReportAssembler::default();
        for _ in 0..=KEY_LIMIT {
            input.push(EV_KEY, 30, 1);
        }
        assert_eq!(
            input.push(EV_SYN, SYN_REPORT, 0),
            Some(ReportResult::ResyncRequired)
        );
    }
}

/// Linux KEY_MAX from input-event-codes.h.
const MAX_KEY_CODE: u16 = 0x2ff;
const MAX_DEVICES: usize = 64;

/// An attachment generation, not a Linux event-node number. Do not reuse IDs
/// when unplugging or deactivating an input device.
#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct AttachmentId(pub u64);

/// A repair of held state, not a new input action. A consumer must cancel
/// affected gestures on release without synthesizing a click or shortcut.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct HeldCorrection {
    pub code: u16,
    pub held: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SeatReport {
    Input(InputReport),
    SnapshotRequired(AttachmentId),
}

#[derive(Default)]
struct AttachedDevice {
    assembler: ReportAssembler,
    held: BTreeSet<u16>,
    needs_snapshot: bool,
}

/// A relative keyboard/pointer seat. This owns per-attachment parsers and
/// held state, not device descriptors. A session backend supplies snapshots.
#[derive(Default)]
pub struct ReportSeat {
    devices: BTreeMap<AttachmentId, AttachedDevice>,
    owners: BTreeMap<u16, usize>,
}

impl ReportSeat {
    pub fn attach(&mut self, device: AttachmentId) -> bool {
        if self.devices.len() >= MAX_DEVICES || self.devices.contains_key(&device) {
            return false;
        }
        self.devices.insert(device, AttachedDevice::default());
        true
    }

    pub fn push(
        &mut self,
        id: AttachmentId,
        kind: u16,
        code: u16,
        value: i32,
    ) -> Option<SeatReport> {
        let device = self.devices.get_mut(&id)?;
        if device.needs_snapshot || (kind == EV_KEY && code > MAX_KEY_CODE) {
            return None;
        }
        match device.assembler.push(kind, code, value)? {
            ReportResult::ResyncRequired => {
                device.needs_snapshot = true;
                Some(SeatReport::SnapshotRequired(id))
            }
            ReportResult::Report(mut report) => {
                report.keys.retain(|change| match change.value {
                    KeyValue::Pressed => {
                        device.held.insert(change.code) && add_owner(&mut self.owners, change.code)
                    }
                    KeyValue::Released => {
                        device.held.remove(&change.code)
                            && remove_owner(&mut self.owners, change.code)
                    }
                    KeyValue::Repeated => device.held.contains(&change.code),
                });
                (report != InputReport::default()).then_some(SeatReport::Input(report))
            }
        }
    }

    /// Supply the complete kernel key/button snapshot for a suspended
    /// attachment. Invalid or unsolicited data does not rearm the assembler.
    pub fn reconcile(&mut self, id: AttachmentId, held: &[u16]) -> Option<Vec<HeldCorrection>> {
        let device = self.devices.get_mut(&id)?;
        if !device.needs_snapshot
            || held.len() > usize::from(MAX_KEY_CODE) + 1
            || held.iter().any(|&code| code > MAX_KEY_CODE)
        {
            return None;
        }

        let snapshot: BTreeSet<_> = held.iter().copied().collect();
        let mut corrections = Vec::new();
        for &code in device.held.difference(&snapshot) {
            if remove_owner(&mut self.owners, code) {
                corrections.push(HeldCorrection { code, held: false });
            }
        }
        for &code in snapshot.difference(&device.held) {
            if add_owner(&mut self.owners, code) {
                corrections.push(HeldCorrection { code, held: true });
            }
        }
        device.held = snapshot;
        device.assembler.resume_after_snapshot();
        device.needs_snapshot = false;
        Some(corrections)
    }

    pub fn detach(&mut self, id: AttachmentId) -> Vec<HeldCorrection> {
        let Some(device) = self.devices.remove(&id) else {
            return Vec::new();
        };
        device
            .held
            .into_iter()
            .filter(|&code| remove_owner(&mut self.owners, code))
            .map(|code| HeldCorrection { code, held: false })
            .collect()
    }

    /// Revokes all attachments and discards incomplete reports on session loss.
    /// New session registrations must use new generation IDs.
    pub fn deactivate(&mut self) -> Vec<HeldCorrection> {
        self.devices.clear();
        std::mem::take(&mut self.owners)
            .into_keys()
            .map(|code| HeldCorrection { code, held: false })
            .collect()
    }
}

fn add_owner(owners: &mut BTreeMap<u16, usize>, code: u16) -> bool {
    let count = owners.entry(code).or_default();
    *count += 1;
    *count == 1
}

fn remove_owner(owners: &mut BTreeMap<u16, usize>, code: u16) -> bool {
    let Some(count) = owners.get_mut(&code) else {
        return false;
    };
    *count -= 1;
    if *count > 0 {
        return false;
    }
    owners.remove(&code);
    true
}

#[cfg(test)]
mod seat_tests {
    use super::*;

    const A: AttachmentId = AttachmentId(10);
    const B: AttachmentId = AttachmentId(11);
    const LEFT: u16 = 0x110;
    const SHIFT: u16 = 42;

    fn key(seat: &mut ReportSeat, id: AttachmentId, code: u16, value: i32) -> Option<SeatReport> {
        assert_eq!(seat.push(id, EV_KEY, code, value), None);
        seat.push(id, EV_SYN, SYN_REPORT, 0)
    }

    fn key_report(code: u16, value: KeyValue) -> Option<SeatReport> {
        Some(SeatReport::Input(InputReport {
            keys: vec![KeyChange { code, value }],
            ..InputReport::default()
        }))
    }

    #[test]
    fn lost_drag_release_is_a_correction_not_a_click_and_motion_is_not_replayed() {
        let mut seat = ReportSeat::default();
        assert!(seat.attach(A));
        assert_eq!(
            key(&mut seat, A, LEFT, 1),
            key_report(LEFT, KeyValue::Pressed)
        );
        assert_eq!(seat.push(A, EV_REL, 0, 100), None);
        assert_eq!(seat.push(A, EV_SYN, SYN_DROPPED, 0), None);
        assert_eq!(
            key(&mut seat, A, LEFT, 0),
            Some(SeatReport::SnapshotRequired(A))
        );
        assert_eq!(key(&mut seat, A, LEFT, 1), None);
        assert_eq!(seat.reconcile(A, &[MAX_KEY_CODE + 1]), None);
        assert_eq!(key(&mut seat, A, LEFT, 1), None);
        assert_eq!(
            seat.reconcile(A, &[]),
            Some(vec![HeldCorrection {
                code: LEFT,
                held: false
            }])
        );
        assert_eq!(seat.push(A, EV_SYN, SYN_REPORT, 0), None);
        assert_eq!(
            key(&mut seat, A, LEFT, 1),
            key_report(LEFT, KeyValue::Pressed)
        );
    }

    #[test]
    fn removal_keeps_shift_held_until_the_last_keyboard_releases() {
        let mut seat = ReportSeat::default();
        assert!(seat.attach(A));
        assert!(seat.attach(B));
        assert_eq!(
            key(&mut seat, A, SHIFT, 1),
            key_report(SHIFT, KeyValue::Pressed)
        );
        assert_eq!(key(&mut seat, B, SHIFT, 1), None);
        assert!(seat.detach(A).is_empty());
        assert_eq!(key(&mut seat, A, SHIFT, 0), None);
        assert_eq!(
            key(&mut seat, B, SHIFT, 0),
            key_report(SHIFT, KeyValue::Released)
        );
        assert!(seat.detach(B).is_empty());
    }

    #[test]
    fn snapshot_press_only_repairs_state_and_deactivation_discards_queued_motion() {
        let mut seat = ReportSeat::default();
        assert!(seat.attach(A));
        assert_eq!(seat.reconcile(A, &[SHIFT]), None);
        seat.push(A, EV_SYN, SYN_DROPPED, 0);
        assert_eq!(
            seat.push(A, EV_SYN, SYN_REPORT, 0),
            Some(SeatReport::SnapshotRequired(A))
        );
        assert_eq!(
            seat.reconcile(A, &[SHIFT, SHIFT]),
            Some(vec![HeldCorrection {
                code: SHIFT,
                held: true
            }])
        );
        assert_eq!(key(&mut seat, A, SHIFT, 1), None);
        assert_eq!(seat.push(A, EV_REL, 0, 70), None);
        assert_eq!(
            seat.deactivate(),
            vec![HeldCorrection {
                code: SHIFT,
                held: false
            }]
        );
        assert_eq!(seat.push(A, EV_SYN, SYN_REPORT, 0), None);
        assert!(seat.attach(B));
        assert_eq!(seat.push(B, EV_SYN, SYN_REPORT, 0), None);
    }
}
