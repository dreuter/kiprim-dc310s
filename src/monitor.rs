use std::time::{Duration, SystemTime};

use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio::time::{MissedTickBehavior, interval};

use crate::client::Dc310s;
use crate::error::Error;
use crate::types::Status;

#[derive(Debug, Clone, Copy)]
pub struct Sample {
    pub at: SystemTime,
    pub status: Status,
}

#[derive(Debug, Clone)]
pub enum Event {
    Sample(Sample),
    /// A poll failed. The loop keeps running unless the connection is closed.
    Error(String),
}

/// Recurring background measurement. Dropping it stops the loop.
pub struct Monitor {
    tx: broadcast::Sender<Event>,
    task: JoinHandle<()>,
}

impl Monitor {
    pub(crate) fn spawn(client: Dc310s, period: Duration) -> Self {
        let (tx, _) = broadcast::channel(256);
        let sender = tx.clone();
        let task = tokio::spawn(async move {
            let mut ticker = interval(period);
            ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                let (event, closed) = match client.status().await {
                    Ok(status) => (
                        Event::Sample(Sample {
                            at: SystemTime::now(),
                            status,
                        }),
                        false,
                    ),
                    Err(e) => (
                        Event::Error(e.to_string()),
                        matches!(e, Error::Closed | Error::Io(_)),
                    ),
                };
                // No receivers is fine: samples are simply dropped.
                let _ = sender.send(event);
                if closed {
                    break;
                }
            }
        });
        Self { tx, task }
    }

    /// A slow receiver skips old events (`RecvError::Lagged`) instead of blocking the loop.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.tx.subscribe()
    }

    /// True once the loop has ended because the connection was lost.
    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.task.abort();
    }
}
