use crate::graph::state::FsState;
use crate::hardware::allocator::BlockAllocator;
use colored::*;
use rustyline::ExternalPrinter;
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::time::{Duration, interval};

/// Spawns a background Tokio interval worker to periodically sweep orphaned sectors
/// even while the interactive REPL is idle at a prompt.
pub fn spawn_background_gc_worker<P: ExternalPrinter + Send + 'static>(
    state: Arc<Mutex<FsState>>,
    allocator: Arc<BlockAllocator>,
    mut ext_printer: Option<P>,
    interval_secs: u64,
) {
    tokio::spawn(async move {
        let mut ticker = interval(Duration::from_secs(interval_secs));
        // Skip the immediate t=0 tick
        ticker.tick().await;

        loop {
            ticker.tick().await;

            let (freed, active) = {
                let mut guard = state.lock().await;
                guard.collect_garbage(&allocator)
            };

            if freed > 0 {
                let msg = format!(
                    "🧹 [Background GC] Reclaimed {} orphaned sectors (Active referenced: {})\n",
                    freed, active
                )
                .cyan()
                .to_string();

                if let Some(printer) = &mut ext_printer {
                    let _ = printer.print(msg);
                } else {
                    print!("{}", msg);
                }
            }
        }
    });
}