use std::fmt::Display;
use std::io::{self, Write};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug)]
pub enum Error {
    /// A failure to report as one message, for which the command exits with 2.
    Exit(String),
    /// Wrong arguments, to report with the help.
    Usage(String),
    /// This process was told to stop, by the signal of this number.
    Interrupted(i32),
}

impl Error {
    pub fn exit(message: impl Into<String>) -> Self {
        Self::Exit(message.into())
    }

    pub fn cannot_read(file: &str, error: impl Display) -> Self {
        Self::Exit(format!("cannot read {file}: {error}"))
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Exit(error.to_string())
    }
}

/// Tell the person who runs it, apart from the result, which goes to stdout.
pub fn log(message: impl AsRef<str>) {
    let _ = io::stderr().write_all(format!("maomao: {}\n", message.as_ref()).as_bytes());
}

/// Print the result. A reader that is gone, such as `head`, is no failure.
pub fn print(text: &str) {
    let _ = io::stdout().write_all(text.as_bytes());
}

/// Print a help or the version, which is all there is to do.
pub fn only_print(text: &str) -> Result<i32> {
    print(&format!("{text}\n"));
    Ok(0)
}
