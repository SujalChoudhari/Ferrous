//! Async Tokio-backed `JobExecutor` and `HostHooks` for `WebRuntime`.

use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    mem,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use boa_engine::{
    Context, JsError, JsResult, JsValue,
    builtins::promise::{OperationType, Promise, PromiseState},
    context::{HostHooks, time::JsInstant},
    job::{GenericJob, IntervalJob, Job, JobExecutor, NativeAsyncJob, PromiseJob, TimeoutJob},
    object::{JsObject, builtins::JsPromise},
};
use futures_util::{FutureExt, stream::FuturesUnordered, stream::StreamExt};
use tokio::task::LocalSet;

#[derive(Debug)]
enum ClockJob {
    Timeout(TimeoutJob),
    Interval(IntervalJob),
}

impl ClockJob {
    fn cancelled(&self) -> bool {
        match self {
            Self::Timeout(t) => t.cancelled(),
            Self::Interval(i) => i.cancelled(),
        }
    }
}

/// Host hooks that track unhandled promise rejections across the event loop.
#[derive(Debug, Default)]
pub struct WebHostHooks {
    unhandled_rejections: RefCell<Vec<(usize, JsValue)>>,
}

impl WebHostHooks {
    /// Returns the first unhandled promise rejection as a `JsError`, if any,
    /// and clears the tracked list.
    pub fn take_unhandled_rejection(&self, context: &mut Context) -> Option<JsError> {
        let mut list = self.unhandled_rejections.borrow_mut();
        if list.is_empty() {
            return None;
        }
        let (_, reason) = list.remove(0);
        list.clear();
        let _ = context;
        Some(JsError::from_opaque(reason))
    }
}

impl HostHooks for WebHostHooks {
    fn promise_rejection_tracker(
        &self,
        promise: &JsObject<Promise>,
        operation: OperationType,
        _context: &mut Context,
    ) {
        let ptr = promise.as_ref() as *const _ as usize;
        let mut list = self.unhandled_rejections.borrow_mut();
        match operation {
            OperationType::Reject => {
                let reason = JsPromise::from_object(promise.clone().upcast())
                    .ok()
                    .and_then(|p| match p.state() {
                        PromiseState::Rejected(r) => Some(r),
                        _ => None,
                    })
                    .unwrap_or_else(JsValue::undefined);
                if !list.iter().any(|(p, _)| *p == ptr) {
                    list.push((ptr, reason));
                }
            }
            OperationType::Handle => {
                list.retain(|(p, _)| *p != ptr);
            }
        }
    }
}

/// Single-threaded Tokio-backed `JobExecutor` for browser-style macrotask/microtask scheduling.
///
/// Microtasks (`PromiseJob` and `GenericJob`) are drained completely after every macrotask
/// (`TimeoutJob` / `IntervalJob` / async completion). When only future timers remain, the
/// executor sleeps via `tokio::time::sleep` instead of busy-waiting.
#[derive(Default)]
pub struct TokioJobExecutor {
    promise_jobs: RefCell<VecDeque<PromiseJob>>,
    async_jobs: RefCell<VecDeque<NativeAsyncJob>>,
    finalization_registry_jobs: RefCell<VecDeque<NativeAsyncJob>>,
    clock_jobs: RefCell<BTreeMap<JsInstant, Vec<ClockJob>>>,
    generic_jobs: RefCell<VecDeque<GenericJob>>,
    stop: Arc<AtomicBool>,
}

impl TokioJobExecutor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancellation_token(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }

    fn clear(&self) {
        self.promise_jobs.borrow_mut().clear();
        self.async_jobs.borrow_mut().clear();
        self.finalization_registry_jobs.borrow_mut().clear();
        self.clock_jobs.borrow_mut().clear();
        self.generic_jobs.borrow_mut().clear();
    }

    fn drain_microtasks(&self, context: &RefCell<&mut Context>) -> JsResult<()> {
        loop {
            let p_jobs = mem::take(&mut *self.promise_jobs.borrow_mut());
            let g_jobs = mem::take(&mut *self.generic_jobs.borrow_mut());
            if p_jobs.is_empty() && g_jobs.is_empty() {
                break;
            }
            for job in p_jobs {
                if let Err(err) = job.call(&mut context.borrow_mut()) {
                    self.clear();
                    return Err(err);
                }
            }
            for job in g_jobs {
                if let Err(err) = job.call(&mut context.borrow_mut()) {
                    self.clear();
                    return Err(err);
                }
            }
        }
        context.borrow_mut().clear_kept_objects();
        Ok(())
    }

    fn pop_next_due_clock_job(&self, now: JsInstant) -> Option<ClockJob> {
        let mut map = self.clock_jobs.borrow_mut();
        while let Some((&due, _)) = map.iter().next() {
            if due > now {
                return None;
            }
            let mut entry = map.first_entry()?;
            let jobs = entry.get_mut();
            if !jobs.is_empty() {
                let job = jobs.remove(0);
                if jobs.is_empty() {
                    entry.remove();
                }
                if !job.cancelled() {
                    return Some(job);
                }
            }
            if map.get(&due).is_some_and(Vec::is_empty) {
                map.remove(&due);
            }
        }
        None
    }

    fn next_clock_deadline(&self) -> Option<JsInstant> {
        let mut map = self.clock_jobs.borrow_mut();
        map.retain(|_, jobs| {
            jobs.retain(|j| !j.cancelled());
            !jobs.is_empty()
        });
        map.keys().next().copied()
    }
}

impl JobExecutor for TokioJobExecutor {
    fn enqueue_job(self: Rc<Self>, job: Job, context: &mut Context) {
        match job {
            Job::PromiseJob(p) => self.promise_jobs.borrow_mut().push_back(p),
            Job::AsyncJob(a) => self.async_jobs.borrow_mut().push_back(a),
            Job::TimeoutJob(t) => {
                let now = context.clock().now();
                self.clock_jobs
                    .borrow_mut()
                    .entry(now + t.timeout())
                    .or_default()
                    .push(ClockJob::Timeout(t));
            }
            Job::IntervalJob(i) => {
                let now = context.clock().now();
                self.clock_jobs
                    .borrow_mut()
                    .entry(now + i.interval())
                    .or_default()
                    .push(ClockJob::Interval(i));
            }
            Job::GenericJob(g) => self.generic_jobs.borrow_mut().push_back(g),
            Job::FinalizationRegistryCleanupJob(fr) => {
                self.finalization_registry_jobs.borrow_mut().push_back(fr);
            }
            _ => {}
        }
    }

    fn run_jobs(self: Rc<Self>, context: &mut Context) -> JsResult<()> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("failed to build tokio current_thread runtime");
        let local = LocalSet::new();
        let ctx_cell = RefCell::new(context);
        local.block_on(&rt, self.run_jobs_async(&ctx_cell))
    }

    async fn run_jobs_async(self: Rc<Self>, context: &RefCell<&mut Context>) -> JsResult<()>
    where
        Self: Sized,
    {
        let mut async_group = FuturesUnordered::new();
        let mut fr_group = FuturesUnordered::new();

        loop {
            if self.stop.load(Ordering::Relaxed) {
                self.stop.store(false, Ordering::Relaxed);
                self.clear();
                return Ok(());
            }

            // 1. Drain all microtasks first.
            self.drain_microtasks(context)?;

            // 2. Spawn any newly queued async / finalization jobs.
            for job in mem::take(&mut *self.async_jobs.borrow_mut()) {
                async_group.push(job.call(context));
            }
            for job in mem::take(&mut *self.finalization_registry_jobs.borrow_mut()) {
                fr_group.push(job.call(context));
            }

            // 3. Poll ready async jobs without blocking.
            while let Some(res) = async_group.next().now_or_never().flatten() {
                if let Err(err) = res {
                    self.clear();
                    return Err(err);
                }
                self.drain_microtasks(context)?;
            }
            while let Some(res) = fr_group.next().now_or_never().flatten() {
                if let Err(err) = res {
                    self.clear();
                    return Err(err);
                }
                self.drain_microtasks(context)?;
            }

            // 4. Run one due timer/interval macrotask, then loop so its microtasks drain
            //    before the next timer callback runs.
            let now = context.borrow().clock().now();
            if let Some(clock_job) = self.pop_next_due_clock_job(now) {
                match clock_job {
                    ClockJob::Timeout(job) => {
                        if let Err(err) = job.call(&mut context.borrow_mut()) {
                            self.clear();
                            return Err(err);
                        }
                    }
                    ClockJob::Interval(job) => {
                        let res = {
                            let mut ctx = context.borrow_mut();
                            let fire_now = ctx.clock().now();
                            let res = job.call(&mut ctx);
                            (res, fire_now)
                        };
                        if let Err(err) = res.0 {
                            self.clear();
                            return Err(err);
                        }
                        if !job.cancelled() {
                            self.clock_jobs
                                .borrow_mut()
                                .entry(res.1 + job.interval())
                                .or_default()
                                .push(ClockJob::Interval(job));
                        }
                    }
                }
                continue;
            }

            // 5. Nothing immediately runnable; check if we are idle or need to await.
            let next_deadline = self.next_clock_deadline();
            let has_microtasks = !self.promise_jobs.borrow().is_empty()
                || !self.generic_jobs.borrow().is_empty()
                || !self.async_jobs.borrow().is_empty();

            if has_microtasks {
                continue;
            }

            match (next_deadline, async_group.is_empty(), fr_group.is_empty()) {
                (None, true, true) => break,
                (Some(deadline), true, true) => {
                    let wait_nanos = deadline
                        .nanos_since_epoch()
                        .saturating_sub(now.nanos_since_epoch())
                        .min(u128::from(u64::MAX)) as u64;
                    let wait_dur = Duration::from_nanos(wait_nanos);
                    tokio::time::sleep_until(tokio::time::Instant::from_std(
                        Instant::now() + wait_dur,
                    ))
                    .await;
                }
                (None, false, _) | (None, true, false) => {
                    tokio::select! {
                        Some(res) = async_group.next(), if !async_group.is_empty() => {
                            if let Err(err) = res {
                                self.clear();
                                return Err(err);
                            }
                        }
                        Some(res) = fr_group.next(), if !fr_group.is_empty() => {
                            if let Err(err) = res {
                                self.clear();
                                return Err(err);
                            }
                        }
                    }
                }
                (Some(deadline), _, _) => {
                    let wait_nanos = deadline
                        .nanos_since_epoch()
                        .saturating_sub(now.nanos_since_epoch())
                        .min(u128::from(u64::MAX)) as u64;
                    let wait_dur = Duration::from_nanos(wait_nanos);
                    let sleep = tokio::time::sleep_until(tokio::time::Instant::from_std(
                        Instant::now() + wait_dur,
                    ));
                    tokio::select! {
                        _ = sleep => {}
                        Some(res) = async_group.next(), if !async_group.is_empty() => {
                            if let Err(err) = res {
                                self.clear();
                                return Err(err);
                            }
                        }
                        Some(res) = fr_group.next(), if !fr_group.is_empty() => {
                            if let Err(err) = res {
                                self.clear();
                                return Err(err);
                            }
                        }
                    }
                }
            }
        }

        Ok(())
    }
}
