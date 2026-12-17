//! Async driver for the Kiprim DC310S programmable power supply.
//!
//! ```no_run
//! # async fn demo() -> kiprim_dc310s::Result<()> {
//! use kiprim_dc310s::Dc310s;
//! let psu = Dc310s::open("/dev/ttyUSB0")?;
//! psu.set_voltage(5.0).await?;
//! psu.set_current(0.5).await?;
//! psu.set_output(true).await?;
//! println!("{:?}", psu.status().await?);
//! # Ok(()) }
//! ```

mod client;
mod error;
mod monitor;
mod protocol;
pub mod sim;
mod types;

pub use client::{DEFAULT_BAUD, Dc310s};
pub use error::{Error, Result};
pub use monitor::{Event, Monitor, Sample};
pub use types::*;
