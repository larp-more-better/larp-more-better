use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::mpsc::{SyncSender, sync_channel};

use anyhow::{Context, Result};

const STACK_BYTES: usize = 16 << 20;
const RESULTS_IN_FLIGHT: usize = 4;

pub fn thread_count(asked: Option<usize>) -> usize {
    asked.filter(|&count| count > 0).unwrap_or_else(|| std::thread::available_parallelism().map_or(4, usize::from))
}

pub fn in_order<T: Sync, R: Send>(
    items: &[T],
    threads: usize,
    work: impl Fn(&T) -> R + Sync,
    mut sink: impl FnMut(usize, R) -> Result<()>,
) -> Result<()> {
    let threads = threads.clamp(1, items.len().max(1));
    // Bound all work between dispatch and the ordered sink, including
    // completed variants waiting for an earlier result.
    let limit = threads * RESULTS_IN_FLIGHT;
    let (submit, inbox) = sync_channel::<(usize, SyncSender<R>)>(limit);
    let inbox = Mutex::new(inbox);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            let (inbox, work) = (&inbox, &work);
            std::thread::Builder::new()
                .stack_size(STACK_BYTES)
                .spawn_scoped(scope, move || {
                    loop {
                        let job = inbox.lock().unwrap_or_else(|e| e.into_inner()).recv();
                        let Ok((index, reply)) = job else { return };
                        if reply.send(work(&items[index])).is_err() {
                            return;
                        }
                    }
                })
                .context("starting a shader worker")?;
        }
        let mut waiting = VecDeque::new();
        let mut next = 0;
        for due in 0..items.len() {
            while next < items.len() && waiting.len() < limit {
                // A dedicated reply lets later workers finish out of order
                // without preventing the oldest result from being returned.
                let (reply, result) = sync_channel(1);
                submit.send((next, reply)).map_err(|_| anyhow::anyhow!("shader workers stopped"))?;
                waiting.push_back(result);
                next += 1;
            }
            let result = waiting.pop_front().expect("the next job is scheduled");
            sink(due, result.recv().context("shader worker stopped before returning a result")?)?;
        }
        drop(submit);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_arrive_once_and_in_item_order() {
        let items: Vec<usize> = (0..1000).collect();
        let mut seen = Vec::new();
        in_order(&items, 8, |&item| item * 3, |index, result| {
            seen.push((index, result));
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, items.iter().map(|&item| (item, item * 3)).collect::<Vec<_>>());
    }

    #[test]
    fn a_failing_sink_stops_the_workers() {
        let items: Vec<usize> = (0..10_000).collect();
        let failed = in_order(&items, 4, |&item| item, |index, _| {
            anyhow::ensure!(index < 5, "stop");
            Ok(())
        });
        assert_eq!(failed.unwrap_err().to_string(), "stop");
    }

    #[test]
    fn limits_the_distance_to_the_ordered_sink() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let items: Vec<usize> = (0..4096).collect();
        let received = AtomicUsize::new(0);
        let threads = 4;
        in_order(&items, threads, |&i| {
            assert!(i < received.load(Ordering::Acquire) + threads * RESULTS_IN_FLIGHT);
            i
        }, |i, item| {
            assert_eq!(i, item);
            received.store(i + 1, Ordering::Release);
            Ok(())
        }).unwrap();
        assert_eq!(received.load(Ordering::Acquire), items.len());
    }

    #[test]
    fn no_items_and_no_threads_are_fine() {
        in_order(&[] as &[u8], 0, |_| (), |_, ()| panic!("nothing to report")).unwrap();
        assert_eq!(thread_count(Some(3)), 3);
        assert!(thread_count(Some(0)) > 0);
    }
}
