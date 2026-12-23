//! Paths relative to a working directory.
//!
//! The filesystem service only knows absolute paths. A working directory is
//! the shell's idea, and it reaches a program as the `PWD` variable
//! ([`crate::Env::path`]).

use alloc::string::String;
use alloc::vec::Vec;

/// The absolute path `input` names from `cwd`, with `.`, `..` and repeated
/// slashes resolved. The parent of `/` is `/`.
pub fn resolve(cwd: &str, input: &str) -> String {
    let base = if input.starts_with('/') { "" } else { cwd };
    let mut parts: Vec<&str> = Vec::new();
    for part in base.split('/').chain(input.split('/')) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    let mut path = String::from("/");
    path.push_str(&parts.join("/"));
    path
}
