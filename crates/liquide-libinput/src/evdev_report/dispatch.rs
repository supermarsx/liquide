//! Bounded dispatch from already-owned input attachments. No device discovery or opening.

use std::{collections::BTreeMap, io};

use super::{AttachmentId, HeldCorrection, InputReport, ReportSeat, SeatReport};

const EVENTS_PER_POLL: usize = 64;

#[derive(Clone, Copy, Debug)]
pub struct DecodedEvent {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

/// One nonblocking, session-owned device. None means idle, never EOF.
/// On revocation, EOF, or disconnect, return an error other than WouldBlock
/// or Interrupted so the pump can detach this device.
pub trait ReportSource {
    fn next_event(&mut self) -> io::Result<Option<DecodedEvent>>;

    /// A complete key/button snapshot for this same attachment.
    fn held_snapshot(&mut self) -> io::Result<Vec<u16>>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum Dispatch {
    Input(InputReport),
    /// Update state or cancel gestures, never synthesize an activation.
    CorrectHeld(HeldCorrection),
}

#[derive(Debug, Default)]
pub struct PollBatch {
    pub events: Vec<Dispatch>,
    pub budget_exhausted: bool,
    pub snapshot_pending: bool,
    pub lost_source: Option<io::Error>,
}

pub struct ReportPump<S> {
    seat: ReportSeat,
    sources: BTreeMap<AttachmentId, S>,
}

impl<S: ReportSource> Default for ReportPump<S> {
    fn default() -> Self {
        Self {
            seat: ReportSeat::default(),
            sources: BTreeMap::new(),
        }
    }
}

impl<S: ReportSource> ReportPump<S> {
    /// Returns ownership of the source on duplicate registration or at capacity.
    pub fn attach(&mut self, id: AttachmentId, source: S) -> Result<(), S> {
        if !self.seat.attach(id) {
            return Err(source);
        }
        self.sources.insert(id, source);
        Ok(())
    }

    pub fn detach(&mut self, id: AttachmentId) -> Vec<HeldCorrection> {
        self.sources.remove(&id);
        self.seat.detach(id)
    }

    pub fn deactivate(&mut self) -> Vec<HeldCorrection> {
        self.sources.clear();
        self.seat.deactivate()
    }

    /// Drive one device for a bounded number of records. After an overrun,
    /// read the snapshot before taking any more records from that device.
    pub fn poll(&mut self, id: AttachmentId) -> PollBatch {
        let mut batch = PollBatch::default();
        for _ in 0..EVENTS_PER_POLL {
            let Some(source) = self.sources.get_mut(&id) else {
                return batch;
            };
            if self
                .seat
                .devices
                .get(&id)
                .is_some_and(|device| device.needs_snapshot)
            {
                match source.held_snapshot() {
                    Ok(snapshot) => {
                        let Some(corrections) = self.seat.reconcile(id, &snapshot) else {
                            return self.lose(id, batch, io::ErrorKind::InvalidData.into());
                        };
                        batch
                            .events
                            .extend(corrections.into_iter().map(Dispatch::CorrectHeld));
                    }
                    Err(error) if retryable(&error) => {
                        batch.snapshot_pending = true;
                        return batch;
                    }
                    Err(error) => return self.lose(id, batch, error),
                }
            }

            match source.next_event() {
                Ok(Some(event)) => {
                    if let Some(SeatReport::Input(report)) =
                        self.seat.push(id, event.kind, event.code, event.value)
                    {
                        batch.events.push(Dispatch::Input(report));
                    }
                }
                Ok(None) => return batch,
                Err(error) if retryable(&error) => return batch,
                Err(error) => return self.lose(id, batch, error),
            }
        }
        batch.budget_exhausted = true;
        batch.snapshot_pending = self
            .seat
            .devices
            .get(&id)
            .is_some_and(|device| device.needs_snapshot);
        batch
    }

    fn lose(&mut self, id: AttachmentId, mut batch: PollBatch, error: io::Error) -> PollBatch {
        batch
            .events
            .extend(self.detach(id).into_iter().map(Dispatch::CorrectHeld));
        batch.lost_source = Some(error);
        batch
    }
}

fn retryable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, collections::VecDeque, rc::Rc};

    use super::*;
    use crate::evdev_report::{EV_KEY, EV_REL, EV_SYN, SYN_DROPPED, SYN_REPORT};

    const ID: AttachmentId = AttachmentId(10);
    const LEFT: u16 = 0x110;

    #[derive(Debug, Default)]
    struct Script {
        events: VecDeque<io::Result<Option<DecodedEvent>>>,
        snapshots: VecDeque<io::Result<Vec<u16>>>,
        reads: usize,
    }

    #[derive(Clone, Debug)]
    struct Fake(Rc<RefCell<Script>>);

    impl ReportSource for Fake {
        fn next_event(&mut self) -> io::Result<Option<DecodedEvent>> {
            let mut script = self.0.borrow_mut();
            script.reads += 1;
            script.events.pop_front().unwrap_or(Ok(None))
        }

        fn held_snapshot(&mut self) -> io::Result<Vec<u16>> {
            self.0
                .borrow_mut()
                .snapshots
                .pop_front()
                .expect("unexpected snapshot request")
        }
    }

    fn ev(kind: u16, code: u16, value: i32) -> io::Result<Option<DecodedEvent>> {
        Ok(Some(DecodedEvent { kind, code, value }))
    }

    #[test]
    fn snapshot_backpressure_does_not_consume_the_following_record() {
        let script = Rc::new(RefCell::new(Script {
            events: [
                ev(EV_KEY, LEFT, 1),
                ev(EV_SYN, SYN_REPORT, 0),
                ev(EV_SYN, SYN_DROPPED, 0),
                ev(EV_KEY, LEFT, 0),
                ev(EV_SYN, SYN_REPORT, 0),
                ev(EV_REL, 0, 7),
                ev(EV_SYN, SYN_REPORT, 0),
            ]
            .into(),
            snapshots: [Err(io::ErrorKind::WouldBlock.into()), Ok(vec![])].into(),
            reads: 0,
        }));
        let mut pump = ReportPump::default();
        pump.attach(ID, Fake(Rc::clone(&script))).unwrap();
        let first = pump.poll(ID);
        assert!(first.snapshot_pending);
        assert_eq!(script.borrow().reads, 5);
        assert!(matches!(first.events.as_slice(), [Dispatch::Input(_)]));
        let after = pump.poll(ID);
        assert!(!after.snapshot_pending);
        let [Dispatch::CorrectHeld(release), Dispatch::Input(motion)] = &after.events[..] else {
            panic!("expected repair before later motion");
        };
        assert_eq!(
            *release,
            HeldCorrection {
                code: LEFT,
                held: false
            }
        );
        assert_eq!(motion.dx, 7);
    }

    #[test]
    fn disconnect_discards_partial_input_and_reports_one_release() {
        let script = Rc::new(RefCell::new(Script {
            events: [
                ev(EV_KEY, LEFT, 1),
                ev(EV_SYN, SYN_REPORT, 0),
                ev(EV_REL, 0, 500),
                Err(io::ErrorKind::UnexpectedEof.into()),
            ]
            .into(),
            ..Script::default()
        }));
        let mut pump = ReportPump::default();
        pump.attach(ID, Fake(script)).unwrap();
        let batch = pump.poll(ID);
        assert_eq!(
            batch.lost_source.unwrap().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert!(matches!(
            batch.events.as_slice(),
            [
                Dispatch::Input(_),
                Dispatch::CorrectHeld(HeldCorrection {
                    code: LEFT,
                    held: false
                })
            ]
        ));
        assert!(pump.poll(ID).lost_source.is_none());
        assert!(pump.deactivate().is_empty());
    }

    #[test]
    fn noisy_device_cannot_exhaust_the_seat_poll() {
        let events = (0..=EVENTS_PER_POLL).map(|_| ev(EV_REL, 0, 1)).collect();
        let script = Rc::new(RefCell::new(Script {
            events,
            ..Script::default()
        }));
        let mut pump = ReportPump::default();
        pump.attach(ID, Fake(Rc::clone(&script))).unwrap();
        assert!(pump.poll(ID).budget_exhausted);
        assert_eq!(script.borrow().reads, EVENTS_PER_POLL);
        assert!(!pump.poll(ID).budget_exhausted);
    }
}
