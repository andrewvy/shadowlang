//! What someone types at the terminal and nobody should read there.

use crate::workspace::{R, err, err_help};

/// A value typed or pasted at a prompt, `<name>: `. A star stands for each character, and Enter
/// ends it. A paste of several lines is refused, with `from_file`, the command that reads the value
/// from a file: the shell would run what is left of it.
pub fn hidden(name: &str, from_file: &str) -> R<String> {
    let stars = rpassword::ConfigBuilder::new().password_feedback_mask('*').build();
    let value = rpassword::prompt_password_with_config(format!("{name}: "), stars).map_err(|e| match e.kind() {
        std::io::ErrorKind::UnexpectedEof => {
            // Ctrl-D leaves the cursor behind the prompt.
            eprintln!();
            err("usage", "nothing was typed")
        }
        _ => err_help("io", format!("can't ask for {name} at this terminal: {e}"), "S0801", &[&format!("put it in a file: `{from_file}`")]),
    })?;
    if more_follows() {
        return Err(err_help("usage", "that was more than one line, and nothing was saved", "S0801", &[&format!("put it in a file: `{from_file}`")]));
    }
    Ok(value)
}

/// Whether more lines came right behind the one that was read, as in a paste. They are thrown away.
#[cfg(unix)]
fn more_follows() -> bool {
    use std::os::fd::AsRawFd;
    std::thread::sleep(std::time::Duration::from_millis(50));
    let Ok(terminal) = std::fs::File::open("/dev/tty") else { return false };
    let fd = terminal.as_raw_fd();
    let mut waiting: libc::c_int = 0;
    // SAFETY: `fd` is open for the length of both calls, and FIONREAD writes one int.
    unsafe {
        if libc::ioctl(fd, libc::FIONREAD, &mut waiting) != 0 {
            return false;
        }
        libc::tcflush(fd, libc::TCIFLUSH);
    }
    // One is the other half of a line's end.
    waiting > 1
}

#[cfg(not(unix))]
fn more_follows() -> bool {
    false
}
