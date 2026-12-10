use crate::foreground::{process_list::observe_policy_process_metadata, ProcessInfo};
use std::{
    fs,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

pub(super) fn with_guarded_process(
    fixture: &str,
    run: impl FnOnce(ProcessInfo, &Path, &mut Child),
) {
    struct DisposableImage(PathBuf);

    impl Drop for DisposableImage {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
            if let Some(directory) = self.0.parent() {
                let _ = fs::remove_dir(directory);
            }
        }
    }

    struct DisposableProcess(Child);

    impl Drop for DisposableProcess {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let name = "audiodg.exe";
    let directory = std::env::current_dir()
        .unwrap()
        .join("target")
        .join(format!("process-guard-{fixture}-{}", std::process::id()));
    fs::create_dir(&directory).unwrap();
    let image = DisposableImage(directory.join(name));
    let ping = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\ping.exe");
    fs::copy(ping, &image.0).unwrap();
    let mut child = DisposableProcess(
        Command::new(&image.0)
            .args(["-n", "30", "127.0.0.1"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut observed = ProcessInfo {
        id: child.0.id(),
        creation_time: None,
        parent_id: Some(std::process::id()),
        session_id: None,
        user_name: None,
        is_service_account: None,
        is_critical: None,
        can_set_information: false,
        name: name.to_owned(),
        image_path: None,
    };
    observe_policy_process_metadata(&mut observed, true);
    let observed_path = observed.image_path.as_ref().unwrap();
    assert!(crate::foreground::same_executable_path(
        &image.0,
        observed_path
    ));
    run(observed, &image.0, &mut child.0);
}
