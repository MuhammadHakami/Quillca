//! Suppress the harmless `Xlib: extension "NV-GLX" missing on display` flood that NVIDIA's libGLX
//! prints under Xwayland (one per GLX call). It's cosmetic and absent on native X11, but it spams the
//! terminal. We splice fd 2 through a pipe and drop only those lines — real errors still pass through.
//! Disabled under `--debug`.

use std::ffi::c_int;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::FromRawFd;

unsafe extern "C" {
    fn pipe(fds: *mut c_int) -> c_int;
    fn dup(fd: c_int) -> c_int;
    fn dup2(oldfd: c_int, newfd: c_int) -> c_int;
    fn close(fd: c_int) -> c_int;
}

/// Replace stderr (fd 2) with a filtered pipe. Best-effort: on any failure we leave stderr alone.
pub fn filter_glx_spam() {
    unsafe {
        let real = dup(2);
        if real < 0 {
            return;
        }
        let mut fds = [0 as c_int; 2];
        if pipe(fds.as_mut_ptr()) != 0 || dup2(fds[1], 2) < 0 {
            close(real);
            return;
        }
        close(fds[1]);
        let read_fd = fds[0];
        std::thread::spawn(move || {
            let reader = BufReader::new(std::fs::File::from_raw_fd(read_fd));
            let mut out = std::fs::File::from_raw_fd(real);
            for line in reader.lines().map_while(Result::ok) {
                if line.contains("NV-GLX") {
                    continue;
                }
                let _ = writeln!(out, "{line}");
            }
        });
    }
}
