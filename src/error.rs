use std::io;

/// Errors returned by the DC310S client.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("serial port error: {0}")]
    Serial(#[from] tokio_serial::Error),
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("no reply to `{0}` within the timeout")]
    Timeout(String),
    #[error("the device rejected `{0}` (replied ERR)")]
    Device(String),
    #[error("cannot parse reply `{reply}` to `{command}`")]
    Parse { command: String, reply: String },
    #[error("{what} {value} is outside {min}..={max}")]
    OutOfRange {
        what: &'static str,
        value: f64,
        min: f64,
        max: f64,
    },
    #[error("the serial connection was closed")]
    Closed,
}

pub type Result<T> = std::result::Result<T, Error>;
