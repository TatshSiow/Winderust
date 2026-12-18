use std::sync::mpsc::Receiver;

use crate::runtime::automation::RuntimeCommandError;

/// A single reply to an already submitted command. Only the existing UI job waits on it.
pub(crate) struct CommandReply<T>(Receiver<Result<T, RuntimeCommandError>>);

impl<T> From<Receiver<Result<T, RuntimeCommandError>>> for CommandReply<T> {
    fn from(receiver: Receiver<Result<T, RuntimeCommandError>>) -> Self {
        Self(receiver)
    }
}

impl<T> CommandReply<T> {
    pub(crate) fn wait(self) -> Result<T, String> {
        self.0
            .recv()
            .map_err(|_| RuntimeCommandError::WorkerExited.to_string())?
            .map_err(|error| error.to_string())
    }

    #[cfg(test)]
    pub(super) fn wait_timeout(self, timeout: std::time::Duration) -> Result<T, String> {
        self.0
            .recv_timeout(timeout)
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())
    }
}

#[test]
fn command_reply_preserves_the_result_and_reports_worker_exit() {
    use std::sync::mpsc::sync_channel;

    for result in [Ok(7), Err(RuntimeCommandError::RuntimeStopped)] {
        let expected = result.as_ref().copied().map_err(ToString::to_string);
        let (sender, receiver) = sync_channel(1);
        sender.send(result).unwrap();
        assert_eq!(CommandReply::from(receiver).wait(), expected);
    }
    let (sender, receiver) = sync_channel(1);
    drop(sender);
    assert_eq!(
        CommandReply::<()>::from(receiver).wait(),
        Err(RuntimeCommandError::WorkerExited.to_string())
    );
}
