use std::fmt;
use std::io;

#[derive(Debug)]
pub enum ScrcpyError {
    Io(io::Error),
    Protocol(String),
    Adb(String),
    Server(String),
    Decoder(String),
    Display(String),
    Config(String),
}

impl fmt::Display for ScrcpyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io error: {e}"),
            Self::Protocol(msg) => write!(f, "protocol error: {msg}"),
            Self::Adb(msg) => write!(f, "adb error: {msg}"),
            Self::Server(msg) => write!(f, "server error: {msg}"),
            Self::Decoder(msg) => write!(f, "decoder error: {msg}"),
            Self::Display(msg) => write!(f, "display error: {msg}"),
            Self::Config(msg) => write!(f, "config error: {msg}"),
        }
    }
}

impl std::error::Error for ScrcpyError {}

impl From<io::Error> for ScrcpyError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

pub type Result<T> = std::result::Result<T, ScrcpyError>;
