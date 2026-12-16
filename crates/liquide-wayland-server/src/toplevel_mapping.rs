//! Commit-time mapping rules for the initial xdg-toplevel handshake.
//! A configured window is not necessarily a mapped or presented window.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Mapping {
    #[default]
    Initial,
    AwaitingAck(u32),
    Ready,
    Mapped,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ToplevelMapping(Mapping);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Attachment {
    Unchanged,
    Null,
    Buffer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Commit {
    Unchanged,
    Configure(u32),
    Import,
    Unmap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MappingError {
    UnconfiguredBuffer,
    UnexpectedAck,
}

impl ToplevelMapping {
    pub(crate) fn ack(&mut self, serial: u32) -> Result<(), MappingError> {
        if self.0 != Mapping::AwaitingAck(serial) {
            return Err(MappingError::UnexpectedAck);
        }
        self.0 = Mapping::Ready;
        Ok(())
    }

    /// Plan without mutating state: a failed pixel import must not map the
    /// window. The caller applies the plan after the request has been accepted.
    pub(crate) fn plan(
        &self,
        attachment: Attachment,
        next_serial: impl FnOnce() -> u32,
    ) -> Result<Commit, MappingError> {
        match (self.0, attachment) {
            (Mapping::Initial | Mapping::AwaitingAck(_), Attachment::Buffer) => {
                Err(MappingError::UnconfiguredBuffer)
            }
            (Mapping::Ready | Mapping::Mapped, Attachment::Buffer) => Ok(Commit::Import),
            (Mapping::Mapped, Attachment::Null) => Ok(Commit::Unmap),
            (Mapping::Initial, _) => Ok(Commit::Configure(next_serial())),
            _ => Ok(Commit::Unchanged),
        }
    }

    pub(crate) fn apply(&mut self, commit: Commit) {
        self.0 = match commit {
            Commit::Unchanged => self.0,
            Commit::Configure(serial) => Mapping::AwaitingAck(serial),
            Commit::Import => Mapping::Mapped,
            Commit::Unmap => Mapping::Initial,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_the_exact_configure_ack_and_an_accepted_import() {
        let mut window = ToplevelMapping::default();
        assert_eq!(
            window.plan(Attachment::Buffer, || 1),
            Err(MappingError::UnconfiguredBuffer)
        );
        let config = window.plan(Attachment::Unchanged, || 42).unwrap();
        assert_eq!(config, Commit::Configure(42));
        window.apply(config);
        assert_eq!(window.ack(41), Err(MappingError::UnexpectedAck));
        assert_eq!(
            window.plan(Attachment::Buffer, || 2),
            Err(MappingError::UnconfiguredBuffer)
        );
        window.ack(42).unwrap();
        assert_eq!(window.ack(42), Err(MappingError::UnexpectedAck));
        assert_eq!(window.plan(Attachment::Buffer, || 2), Ok(Commit::Import));
        assert_eq!(window.0, Mapping::Ready);
        window.apply(Commit::Import);
        assert_eq!(window.0, Mapping::Mapped);
    }

    #[test]
    fn null_attachment_unmaps_but_unchanged_does_not() {
        let mut window = ToplevelMapping(Mapping::Mapped);
        assert_eq!(
            window.plan(Attachment::Unchanged, || 9),
            Ok(Commit::Unchanged)
        );
        assert_eq!(window.plan(Attachment::Null, || 9), Ok(Commit::Unmap));
        window.apply(Commit::Unmap);
        assert_eq!(
            window.plan(Attachment::Buffer, || 9),
            Err(MappingError::UnconfiguredBuffer)
        );
        assert_eq!(
            window.plan(Attachment::Unchanged, || 9),
            Ok(Commit::Configure(9))
        );
    }
}
