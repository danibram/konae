use std::{io, process::ExitStatus};

use tokio::process::{Child as Process, ChildStdout, Command};

pub(crate) struct Child(Option<Process>);

impl Child {
    pub(crate) fn spawn(command: &mut Command) -> io::Result<Self> {
        Ok(Self(Some(command.kill_on_drop(true).spawn()?)))
    }

    pub(crate) fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.0.as_mut()?.stdout.take()
    }

    #[cfg(any(test, target_os = "macos"))]
    pub(crate) fn id(&self) -> Option<u32> {
        self.0.as_ref()?.id()
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let status = self.running().try_wait()?;
        if status.is_some() {
            self.0.take();
        }
        Ok(status)
    }

    pub(crate) async fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.running().wait().await?;
        self.0.take();
        Ok(status)
    }

    pub(crate) async fn kill(&mut self) -> io::Result<()> {
        self.running().start_kill()?;
        self.wait().await?;
        Ok(())
    }

    fn running(&mut self) -> &mut Process {
        self.0.as_mut().expect("The child has not been reaped")
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if let Some(mut process) = self.0.take() {
            let _ = process.start_kill();
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    let _ = process.wait().await;
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn dropping_a_running_child_kills_and_reaps_it() {
        let child = Child::spawn(Command::new("/bin/sleep").arg("60")).unwrap();
        let pid = i32::try_from(child.id().unwrap()).unwrap();
        drop(child);

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if unsafe { libc::kill(pid, 0) } != 0 {
                    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("The runtime reaps a cancelled child");
    }
}
