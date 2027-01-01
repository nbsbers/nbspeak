//! 采集线程生命周期：停止标志、可唤醒等待与幂等 join。
//!
//! 屏幕采集与系统声音采集的 worker 线程都在内部循环中定期检查 [`CaptureLifecycle::stop_requested`]，
//! 并由 [`CaptureLifecycle::wait_timeout`] 提供有界等待。停止句柄时先置位停止标志并唤醒等待，
//! 再 join 所有注册线程，保证重复调用 `stop()` 与 `Drop` 都安全且不会残留线程。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
#[cfg(test)]
use std::thread;
use std::time::Duration;

/// 共享的唤醒器：与 [`CaptureLifecycle`] 的停止标志配合使用。
pub(crate) struct Waker {
    mutex: Mutex<()>,
    condvar: Condvar,
}

impl Waker {
    fn new() -> Self {
        Self {
            mutex: Mutex::new(()),
            condvar: Condvar::new(),
        }
    }

    /// 唤醒所有等待者。
    pub(crate) fn notify_all(&self) {
        let _guard = self.mutex.lock().unwrap_or_else(|e| e.into_inner());
        self.condvar.notify_all();
    }

    /// 等待最多 `timeout`，或在被唤醒时提前返回。
    pub(crate) fn wait_timeout(&self, timeout: Duration) {
        let guard = self.mutex.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self
            .condvar
            .wait_timeout(guard, timeout)
            .unwrap_or_else(|e| e.into_inner());
    }
}

/// 采集任务生命周期控制器。
pub(crate) struct CaptureLifecycle {
    stop: Arc<AtomicBool>,
    waker: Arc<Waker>,
    error: Mutex<Option<String>>,
    counter: AtomicU64,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl CaptureLifecycle {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            stop: Arc::new(AtomicBool::new(false)),
            waker: Arc::new(Waker::new()),
            error: Mutex::new(None),
            counter: AtomicU64::new(0),
            threads: Mutex::new(Vec::new()),
        })
    }

    /// 供 worker 线程持有的停止标志副本。
    pub(crate) fn stop_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }

    /// 供 worker 线程持有的唤醒器副本。
    pub(crate) fn waker(&self) -> Arc<Waker> {
        Arc::clone(&self.waker)
    }

    /// 是否已请求停止。
    pub(crate) fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    /// 请求停止并唤醒所有等待者（不 join）。
    pub(crate) fn signal_stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.waker.notify_all();
    }

    /// 记录首个错误状态；用户主动停止后不再记录。
    pub(crate) fn set_error(&self, message: impl Into<String>) {
        if self.stop_requested() {
            return;
        }
        let mut slot = self.error.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(message.into());
        }
    }

    /// 最近一次错误状态。
    pub(crate) fn error(&self) -> Option<String> {
        self.error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 累加事件计数（帧或音频块）。
    pub(crate) fn inc_counter(&self, delta: u64) -> u64 {
        self.counter.fetch_add(delta, Ordering::Relaxed) + delta
    }

    /// 事件计数。
    pub(crate) fn counter(&self) -> u64 {
        self.counter.load(Ordering::Relaxed)
    }

    /// 注册一个需要 join 的工作线程。
    pub(crate) fn register_thread(&self, handle: JoinHandle<()>) {
        self.threads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(handle);
    }

    /// 停止并 join 所有已注册线程。可重复调用。
    pub(crate) fn stop(&self) {
        self.signal_stop();
        let handles: Vec<JoinHandle<()>> = {
            let mut guard = self.threads.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        for handle in handles {
            let _ = handle.join();
        }
    }
}

impl Drop for CaptureLifecycle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 通用停止句柄基类，被屏幕与系统声音采集句柄包装。
pub(crate) struct ThreadedHandle {
    lifecycle: Arc<CaptureLifecycle>,
}

impl ThreadedHandle {
    pub(crate) fn new(lifecycle: Arc<CaptureLifecycle>) -> Self {
        Self { lifecycle }
    }

    pub(crate) fn stop(&self) {
        self.lifecycle.stop();
    }

    pub(crate) fn is_running(&self) -> bool {
        !self.lifecycle.stop_requested()
    }

    pub(crate) fn last_error(&self) -> Option<String> {
        self.lifecycle.error()
    }

    pub(crate) fn counter(&self) -> u64 {
        self.lifecycle.counter()
    }
}

impl Drop for ThreadedHandle {
    fn drop(&mut self) {
        self.lifecycle.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_stop_is_idempotent_and_joins_worker() {
        let lifecycle = CaptureLifecycle::new();
        let exited = Arc::new(AtomicBool::new(false));
        let flag = lifecycle.stop_flag();
        let waker = lifecycle.waker();
        let exited_thread = Arc::clone(&exited);
        let handle = thread::spawn(move || {
            while !flag.load(Ordering::Acquire) {
                waker.wait_timeout(Duration::from_millis(10));
            }
            exited_thread.store(true, Ordering::Release);
        });
        lifecycle.register_thread(handle);

        lifecycle.stop();
        lifecycle.stop();
        assert!(lifecycle.stop_requested());
        assert!(exited.load(Ordering::Acquire));
    }

    #[test]
    fn error_is_kept_only_when_not_stopped() {
        let lifecycle = CaptureLifecycle::new();
        lifecycle.set_error("boom");
        assert_eq!(lifecycle.error().as_deref(), Some("boom"));
        lifecycle.set_error("second");
        assert_eq!(lifecycle.error().as_deref(), Some("boom"));

        let lifecycle2 = CaptureLifecycle::new();
        lifecycle2.signal_stop();
        lifecycle2.set_error("ignored");
        assert_eq!(lifecycle2.error(), None);
    }

    #[test]
    fn counter_and_handle_delegate() {
        let lifecycle = CaptureLifecycle::new();
        assert_eq!(lifecycle.inc_counter(1), 1);
        assert_eq!(lifecycle.inc_counter(2), 3);
        let handle = ThreadedHandle::new(Arc::clone(&lifecycle));
        assert!(handle.is_running());
        assert_eq!(handle.counter(), 3);
        handle.stop();
        assert!(!handle.is_running());
    }
}
