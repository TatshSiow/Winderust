mod ui {
    use windows_sys::Win32::System::Threading::*;

    fn bypass() {
        let _ = (OpenProcess, OpenThread);
    }
}

mod application {
    use windows_sys::Win32::System::Threading as threads;

    fn bypass() {
        use threads::*;
        let _ = (OpenProcess, OpenThread);
    }
}
