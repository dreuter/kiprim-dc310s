use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;
use tokio::time::timeout;
use tokio_serial::{ClearBuffer, SerialPort, SerialPortBuilderExt};

use crate::error::{Error, Result};
use crate::monitor::Monitor;
use crate::protocol::*;
use crate::types::*;

pub const DEFAULT_BAUD: u32 = 115_200;

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// How long the first request waits for leftover bytes to stop arriving.
const STARTUP_DRAIN: Duration = Duration::from_millis(100);

struct Link {
    io: BufReader<Box<dyn Io>>,
    /// Bytes of a reply line that has not been completed yet.
    partial: Vec<u8>,
    /// No request has been sent on this connection yet.
    fresh: bool,
}

impl Link {
    /// Throws away unread input: replies left over from an earlier process or
    /// a reply that arrived after its query timed out. Without this, every
    /// later reply would be read as the answer to the wrong command. Stops
    /// once nothing arrives for `quiet`; `Duration::ZERO` only takes what is
    /// already there.
    async fn discard_input(&mut self, quiet: Duration) -> Result<()> {
        self.partial.clear();
        loop {
            match timeout(quiet, self.io.fill_buf()).await {
                Err(_) => return Ok(()),
                Ok(Err(e)) => return Err(e.into()),
                Ok(Ok([])) => return Err(Error::Closed),
                Ok(Ok(buf)) => {
                    let n = buf.len();
                    self.io.consume(n);
                }
            }
        }
    }

    async fn send(&mut self, command: &str) -> Result<()> {
        let quiet = if self.fresh {
            STARTUP_DRAIN
        } else {
            Duration::ZERO
        };
        self.fresh = false;
        self.discard_input(quiet).await?;
        self.io.write_all(command.as_bytes()).await?;
        self.io.write_all(b"\n").await?;
        self.io.flush().await?;
        Ok(())
    }

    /// Reads one non-empty line, or `None` if nothing arrives within `wait`.
    async fn read_line(&mut self, wait: Duration) -> Result<Option<String>> {
        loop {
            let read = timeout(wait, self.io.read_until(b'\n', &mut self.partial)).await;
            match read {
                Err(_) => return Ok(None),
                Ok(Err(e)) => return Err(e.into()),
                Ok(Ok(0)) => return Err(Error::Closed),
                Ok(Ok(_)) => {
                    let bytes = std::mem::take(&mut self.partial);
                    let line = String::from_utf8_lossy(&bytes).trim().to_string();
                    if !line.is_empty() {
                        return Ok(Some(line));
                    }
                }
            }
        }
    }
}

/// Async client for the Kiprim DC310S. Cloning is cheap; all clones share one
/// connection and requests are serialised, so it is safe to use a [`Monitor`]
/// and send commands at the same time.
#[derive(Clone)]
pub struct Dc310s {
    link: Arc<Mutex<Link>>,
    timeout: Duration,
    settle: Duration,
    info_supported: Arc<AtomicBool>,
}

impl Dc310s {
    /// Opens a serial port with the unit's fixed settings (115200 8N1).
    pub fn open(path: &str) -> Result<Self> {
        Self::open_with_baud(path, DEFAULT_BAUD)
    }

    pub fn open_with_baud(path: &str, baud: u32) -> Result<Self> {
        let port = tokio_serial::new(path, baud).open_native_async()?;
        // Drop whatever the OS buffered before we opened the port.
        port.clear(ClearBuffer::All)?;
        Ok(Self::from_stream(port))
    }

    /// Wraps any byte stream. Used for tests with a simulated device.
    pub fn from_stream(io: impl AsyncRead + AsyncWrite + Unpin + Send + 'static) -> Self {
        let io: Box<dyn Io> = Box::new(io);
        Self {
            link: Arc::new(Mutex::new(Link {
                io: BufReader::new(io),
                partial: Vec::new(),
                fresh: true,
            })),
            timeout: Duration::from_secs(1),
            settle: Duration::from_millis(50),
            info_supported: Arc::new(AtomicBool::new(true)),
        }
    }

    /// How long to wait for the reply to a query (default 1 s).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// How long to wait after a set command for an optional `ERR` reply
    /// (default 50 ms). The unit is not known to answer valid set commands.
    pub fn with_settle(mut self, settle: Duration) -> Self {
        self.settle = settle;
        self
    }

    /// Sends a raw query and returns the reply line.
    pub async fn query(&self, command: &str) -> Result<String> {
        let mut link = self.link.lock().await;
        link.send(command).await?;
        match link.read_line(self.timeout).await? {
            None => Err(Error::Timeout(command.into())),
            Some(r) if r.eq_ignore_ascii_case("ERR") => Err(Error::Device(command.into())),
            Some(r) => Ok(r),
        }
    }

    /// Sends a raw set command.
    pub async fn command(&self, command: &str) -> Result<()> {
        let mut link = self.link.lock().await;
        link.send(command).await?;
        match link.read_line(self.settle).await? {
            Some(r) if r.eq_ignore_ascii_case("ERR") => Err(Error::Device(command.into())),
            _ => Ok(()),
        }
    }

    async fn query_f64(&self, command: &str) -> Result<f64> {
        parse_f64(command, &self.query(command).await?)
    }

    async fn query_bool(&self, command: &str) -> Result<bool> {
        parse_bool(command, &self.query(command).await?)
    }

    // --- IEEE 488.2 ---

    pub async fn identify(&self) -> Result<Identity> {
        parse_identity("*IDN?", &self.query("*IDN?").await?)
    }

    /// Resets the unit to factory defaults.
    pub async fn reset(&self) -> Result<()> {
        self.command("*RST").await
    }

    // --- measurement ---

    pub async fn measure_voltage(&self) -> Result<f64> {
        self.query_f64("MEAS:VOLT?").await
    }

    pub async fn measure_current(&self) -> Result<f64> {
        self.query_f64("MEAS:CURR?").await
    }

    pub async fn measure_power(&self) -> Result<f64> {
        self.query_f64("MEAS:POW?").await
    }

    pub async fn measure_all(&self) -> Result<Measurement> {
        parse_measurement("MEAS:ALL?", &self.query("MEAS:ALL?").await?)
    }

    /// Measurement plus fault flags and operating mode.
    pub async fn measure_all_info(&self) -> Result<(Measurement, Detail)> {
        parse_info("MEAS:ALL:INFO?", &self.query("MEAS:ALL:INFO?").await?)
    }

    /// Best available snapshot. Uses `MEAS:ALL:INFO?`; if the unit does not
    /// answer it, falls back (and remembers) to `MEAS:ALL?` plus `OUTP?`,
    /// in which case [`Status::detail`] is `None`.
    pub async fn status(&self) -> Result<Status> {
        if self.info_supported.load(Ordering::Relaxed) {
            match self.measure_all_info().await {
                Ok((measurement, detail)) => {
                    return Ok(Status {
                        measurement,
                        output: matches!(
                            detail.mode,
                            Mode::ConstantVoltage | Mode::ConstantCurrent
                        ),
                        detail: Some(detail),
                    });
                }
                // Only an explicit ERR means the unit lacks the command; a
                // timeout or garbled reply is a transient error, not a reason
                // to give up on it for the rest of the session.
                Err(Error::Device(_)) => {
                    self.info_supported.store(false, Ordering::Relaxed);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(Status {
            measurement: self.measure_all().await?,
            output: self.output().await?,
            detail: None,
        })
    }

    // --- output setup ---

    pub async fn output(&self) -> Result<bool> {
        self.query_bool("OUTP?").await
    }

    pub async fn set_output(&self, on: bool) -> Result<()> {
        self.command(if on { "OUTP ON" } else { "OUTP OFF" }).await
    }

    pub async fn voltage(&self) -> Result<f64> {
        self.query_f64("VOLT?").await
    }

    /// Sets the output voltage (0..=30 V).
    pub async fn set_voltage(&self, volts: f64) -> Result<()> {
        let v = check_range("voltage", volts, MAX_VOLTAGE)?;
        self.command(&format!("VOLT {}", format_value(v))).await
    }

    pub async fn current(&self) -> Result<f64> {
        self.query_f64("CURR?").await
    }

    /// Sets the output current (0..=10 A).
    pub async fn set_current(&self, amps: f64) -> Result<()> {
        let a = check_range("current", amps, MAX_CURRENT)?;
        self.command(&format!("CURR {}", format_value(a))).await
    }

    /// Over-voltage protection value.
    pub async fn voltage_limit(&self) -> Result<f64> {
        self.query_f64("VOLT:LIM?").await
    }

    /// Sets the over-voltage protection value (0..=32 V).
    pub async fn set_voltage_limit(&self, volts: f64) -> Result<()> {
        let v = check_range("over-voltage limit", volts, MAX_OVP)?;
        self.command(&format!("VOLT:LIM {}", format_value(v))).await
    }

    /// Over-current protection value.
    pub async fn current_limit(&self) -> Result<f64> {
        self.query_f64("CURR:LIM?").await
    }

    /// Sets the over-current protection value (0..=10.2 A).
    pub async fn set_current_limit(&self, amps: f64) -> Result<()> {
        let a = check_range("over-current limit", amps, MAX_OCP)?;
        self.command(&format!("CURR:LIM {}", format_value(a))).await
    }

    /// Reads all configured values.
    pub async fn settings(&self) -> Result<Settings> {
        Ok(Settings {
            output: self.output().await?,
            voltage: self.voltage().await?,
            current: self.current().await?,
            ovp: self.voltage_limit().await?,
            ocp: self.current_limit().await?,
        })
    }

    // --- system ---

    /// Locks the front-panel controls for remote operation (`SYST:REM`).
    pub async fn remote(&self) -> Result<()> {
        self.command("SYST:REM").await
    }

    /// Unlocks the front-panel controls (`SYST:LOC`).
    pub async fn local(&self) -> Result<()> {
        self.command("SYST:LOC").await
    }

    // --- monitoring ---

    /// Starts a background task that polls [`status`](Self::status) every
    /// `interval` and broadcasts the results.
    pub fn monitor(&self, interval: Duration) -> Monitor {
        Monitor::spawn(self.clone(), interval)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::Simulator;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

    async fn serve(stream: DuplexStream, mut sim: Simulator) {
        let (rd, mut wr) = tokio::io::split(stream);
        let mut lines = BufReader::new(rd).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(reply) = sim.handle(&line) {
                wr.write_all(format!("{reply}\r\n").as_bytes())
                    .await
                    .unwrap();
            }
        }
    }

    fn client_with(sim: Simulator) -> Dc310s {
        let (a, b) = tokio::io::duplex(1024);
        tokio::spawn(serve(b, sim));
        Dc310s::from_stream(a).with_settle(Duration::from_millis(5))
    }

    fn client(info: bool) -> Dc310s {
        let sim = Simulator::new().with_load(1.0);
        client_with(if info { sim } else { sim.without_info() })
    }

    #[tokio::test]
    async fn identify_and_set_get() {
        let c = client(true);
        assert_eq!(c.identify().await.unwrap().model, "DC310S");
        c.set_voltage(5.0).await.unwrap();
        c.set_current(1.5).await.unwrap();
        assert_eq!(c.voltage().await.unwrap(), 5.0);
        assert_eq!(c.current().await.unwrap(), 1.5);
    }

    #[tokio::test]
    async fn rejects_out_of_range_without_sending() {
        let c = client(true);
        assert!(matches!(
            c.set_voltage(31.0).await,
            Err(Error::OutOfRange { .. })
        ));
        assert!(c.set_current(f64::NAN).await.is_err());
        assert!(c.set_voltage_limit(-1.0).await.is_err());
    }

    #[tokio::test]
    async fn unknown_command_is_device_error() {
        let c = client(true);
        assert!(matches!(c.query("BOGUS?").await, Err(Error::Device(_))));
        assert!(matches!(c.command("BOGUS 1").await, Err(Error::Device(_))));
    }

    #[tokio::test]
    async fn status_uses_info() {
        let c = client(true);
        c.set_voltage(2.0).await.unwrap();
        c.set_current(3.0).await.unwrap();
        c.set_output(true).await.unwrap();
        let s = c.status().await.unwrap();
        assert!(s.output);
        assert_eq!(s.measurement.power, 4.0); // 2 V into 1 ohm
        assert_eq!(s.detail.unwrap().mode, Mode::ConstantVoltage);
        c.set_current(1.0).await.unwrap();
        let s = c.status().await.unwrap();
        assert_eq!(s.detail.unwrap().mode, Mode::ConstantCurrent);
        assert_eq!(s.measurement.voltage, 1.0);
    }

    #[tokio::test]
    async fn status_falls_back_without_info() {
        let c = client(false);
        let s = c.status().await.unwrap();
        assert!(!s.output);
        assert!(s.detail.is_none());
    }

    /// Writes `stale` before the client's first request, then serves `sim`.
    fn client_with_stale_input(stale: &'static str) -> Dc310s {
        let (a, mut b) = tokio::io::duplex(1024);
        tokio::spawn(async move {
            b.write_all(stale.as_bytes()).await.unwrap();
            serve(b, Simulator::new()).await;
        });
        Dc310s::from_stream(a).with_settle(Duration::from_millis(5))
    }

    #[tokio::test]
    async fn leftover_input_is_dropped_at_start() {
        let c = client_with_stale_input("0.000,0.000,0.000,OFF,OFF,OFF,0\r\nOFF\r\n12.0");
        assert_eq!(c.identify().await.unwrap().model, "DC310S");
        assert!(c.status().await.unwrap().detail.is_some());
    }

    #[tokio::test]
    async fn late_reply_is_dropped_before_next_request() {
        // A device that answers the first query only after the client gave up.
        let (a, b) = tokio::io::duplex(1024);
        tokio::spawn(async move {
            let (rd, mut wr) = tokio::io::split(b);
            let mut lines = BufReader::new(rd).lines();
            let mut sim = Simulator::new();
            let mut first = true;
            while let Ok(Some(line)) = lines.next_line().await {
                if first {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    first = false;
                }
                if let Some(reply) = sim.handle(&line) {
                    wr.write_all(format!("{reply}\r\n").as_bytes())
                        .await
                        .unwrap();
                }
            }
        });
        let c = Dc310s::from_stream(a).with_timeout(Duration::from_millis(20));
        assert!(matches!(c.identify().await, Err(Error::Timeout(_))));
        tokio::time::sleep(Duration::from_millis(60)).await;
        // The late *IDN? reply must not be taken as the answer to VOLT?.
        assert_eq!(c.voltage().await.unwrap(), 0.0);
        // And a timeout must not disable MEAS:ALL:INFO? for later polls.
        assert!(c.status().await.unwrap().detail.is_some());
    }

    #[tokio::test]
    async fn query_times_out() {
        let (a, _keep) = tokio::io::duplex(64);
        let c = Dc310s::from_stream(a).with_timeout(Duration::from_millis(20));
        assert!(matches!(c.voltage().await, Err(Error::Timeout(_))));
    }

    #[tokio::test]
    async fn closed_connection_is_reported() {
        let (a, b) = tokio::io::duplex(64);
        drop(b);
        let c = Dc310s::from_stream(a);
        assert!(c.voltage().await.is_err());
    }

    #[tokio::test]
    async fn monitor_broadcasts_samples() {
        use crate::monitor::Event;
        let c = client(true);
        let m = c.monitor(Duration::from_millis(10));
        let mut rx = m.subscribe();
        for _ in 0..3 {
            assert!(matches!(rx.recv().await.unwrap(), Event::Sample(_)));
        }
    }
}
