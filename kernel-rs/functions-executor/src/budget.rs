use crate::ExecutionBudget;
use std::{
    fmt,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetError {
    DeadlineExceeded,
    Cancelled,
}
impl BudgetError {
    pub fn code(self) -> &'static str {
        match self {
            Self::DeadlineExceeded => "deadline_exceeded",
            Self::Cancelled => "cancelled",
        }
    }
}
impl fmt::Display for BudgetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}
impl std::error::Error for BudgetError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MutationOutcomeState {
    Clean,
    Committing,
    Committed,
    Uncertain,
}
impl MutationOutcomeState {
    pub fn may_have_committed(self) -> bool {
        self != Self::Clean
    }
}

struct Shared {
    deadline: Instant,
    cancelled: AtomicBool,
    mutation: AtomicU8,
    abort: Mutex<AbortState>,
    wait: Mutex<()>,
    wake: Condvar,
}
enum AbortState {
    Idle,
    Armed(Arc<dyn Fn() + Send + Sync>),
    Requested,
}

pub(super) struct AbortRegistration<'a, B: ExecutionBudget> {
    budget: &'a B,
    active: Arc<Mutex<bool>>,
}

impl<'a, B: ExecutionBudget> AbortRegistration<'a, B> {
    pub(super) fn new(budget: &'a B, terminate: impl Fn() + Send + Sync + 'static) -> Self {
        let active = Arc::new(Mutex::new(true));
        let registration = Self {
            budget,
            active: active.clone(),
        };
        budget.register_abort_handler(Arc::new(move || {
            let active = active.lock().unwrap();
            if *active {
                terminate();
            }
        }));
        registration
    }
}

impl<B: ExecutionBudget> Drop for AbortRegistration<'_, B> {
    fn drop(&mut self) {
        *self.active.lock().unwrap() = false;
        self.budget.clear_abort_handler();
    }
}

#[derive(Clone)]
pub struct Budget {
    shared: Arc<Shared>,
}
impl Budget {
    pub fn new(duration: Duration) -> Self {
        Self::until(Instant::now() + duration)
    }
    pub fn until(deadline: Instant) -> Self {
        Self {
            shared: Arc::new(Shared {
                deadline,
                cancelled: AtomicBool::new(false),
                mutation: AtomicU8::new(MutationOutcomeState::Clean as u8),
                abort: Mutex::new(AbortState::Idle),
                wait: Mutex::new(()),
                wake: Condvar::new(),
            }),
        }
    }
    pub fn deadline(&self) -> Instant {
        self.shared.deadline
    }
    pub fn check(&self) -> Result<(), BudgetError> {
        if Instant::now() >= self.shared.deadline {
            return Err(BudgetError::DeadlineExceeded);
        }
        if self.shared.cancelled.load(Ordering::SeqCst) {
            return Err(BudgetError::Cancelled);
        }
        Ok(())
    }
    pub fn remaining(&self) -> Result<Duration, BudgetError> {
        self.check()?;
        let left = self
            .shared
            .deadline
            .saturating_duration_since(Instant::now());
        if left.is_zero() {
            Err(BudgetError::DeadlineExceeded)
        } else {
            Ok(left)
        }
    }
    pub fn cancel(&self) -> MutationOutcomeState {
        let _guard = self.shared.wait.lock().unwrap();
        self.shared.cancelled.store(true, Ordering::SeqCst);
        self.shared.wake.notify_all();
        self.mutation_outcome()
    }
    pub fn abort(&self) -> MutationOutcomeState {
        let handler = {
            let mut abort = self.shared.abort.lock().unwrap();
            std::mem::replace(&mut *abort, AbortState::Requested)
        };
        let outcome = self.cancel();
        if let AbortState::Armed(handler) = handler {
            handler();
        }
        outcome
    }
    pub fn clear_abort_handler(&self) {
        let mut abort = self.shared.abort.lock().unwrap();
        if let AbortState::Armed(_) = *abort {
            *abort = AbortState::Idle;
        }
    }
    pub fn register_abort_handler(&self, handler: Arc<dyn Fn() + Send + Sync>) {
        {
            let mut abort = self.shared.abort.lock().unwrap();
            if !matches!(*abort, AbortState::Requested) {
                *abort = AbortState::Armed(handler);
                return;
            }
        }
        handler();
    }
    pub fn mutation_outcome(&self) -> MutationOutcomeState {
        match self.shared.mutation.load(Ordering::SeqCst) {
            state if state == MutationOutcomeState::Clean as u8 => MutationOutcomeState::Clean,
            state if state == MutationOutcomeState::Committing as u8 => {
                MutationOutcomeState::Committing
            }
            state if state == MutationOutcomeState::Committed as u8 => {
                MutationOutcomeState::Committed
            }
            _ => MutationOutcomeState::Uncertain,
        }
    }
    pub fn failure_code(&self) -> Option<&'static str> {
        self.check().err().map(|error| {
            if self.mutation_outcome().may_have_committed() {
                "mutation_outcome_unknown"
            } else {
                error.code()
            }
        })
    }
    pub fn wait_retry(&self) -> Result<(), BudgetError> {
        let guard = self.shared.wait.lock().unwrap();
        let wait = self.remaining()?.min(Duration::from_millis(1));
        let _guard = self.shared.wake.wait_timeout(guard, wait).unwrap();
        self.check()
    }
    pub fn commit<T, E: From<BudgetError>>(
        &self,
        commit: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        self.transition_mutation(
            MutationOutcomeState::Clean,
            MutationOutcomeState::Committing,
        );
        self.check()?;
        let value = commit()?;
        self.shared
            .mutation
            .store(MutationOutcomeState::Committed as u8, Ordering::SeqCst);
        Ok(value)
    }
    pub fn rolled_back(&self) {
        self.transition_mutation(
            MutationOutcomeState::Committing,
            MutationOutcomeState::Clean,
        );
    }
    pub fn uncertain(&self) {
        self.shared
            .mutation
            .store(MutationOutcomeState::Uncertain as u8, Ordering::SeqCst);
    }
    fn transition_mutation(&self, from: MutationOutcomeState, to: MutationOutcomeState) {
        let _ = self.shared.mutation.compare_exchange(
            from as u8,
            to as u8,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
    }
}

impl crate::ExecutionBudget for Budget {
    fn deadline(&self) -> Instant {
        self.deadline()
    }
    fn is_cancelled(&self) -> bool {
        self.shared.cancelled.load(Ordering::SeqCst)
    }
    fn register_abort_handler(&self, handler: Arc<dyn Fn() + Send + Sync>) {
        Budget::register_abort_handler(self, handler);
    }
    fn clear_abort_handler(&self) {
        Budget::clear_abort_handler(self);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn abort_runs_the_registered_handler_once() {
        let budget = Budget::new(Duration::from_secs(1));
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        budget.register_abort_handler(Arc::new(move || {
            observed.fetch_add(1, Ordering::SeqCst);
        }));

        assert_eq!(budget.abort(), MutationOutcomeState::Clean);
        assert_eq!(budget.failure_code(), Some("cancelled"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn ordinary_cancellation_does_not_run_the_abort_handler() {
        let budget = Budget::new(Duration::from_secs(1));
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        budget.register_abort_handler(Arc::new(move || {
            observed.fetch_add(1, Ordering::SeqCst);
        }));

        budget.cancel();
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn registering_after_abort_runs_the_handler() {
        let budget = Budget::new(Duration::from_secs(1));
        let calls = Arc::new(AtomicUsize::new(0));
        assert_eq!(budget.abort(), MutationOutcomeState::Clean);

        let observed = calls.clone();
        budget.register_abort_handler(Arc::new(move || {
            observed.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn finished_invocation_disarms_an_abort_already_taken_from_the_budget() {
        let budget = Budget::new(Duration::from_secs(1));
        let registration = AbortRegistration::new(&budget, || panic!("invocation already ended"));
        let previous = std::mem::replace(
            &mut *budget.shared.abort.lock().unwrap(),
            AbortState::Requested,
        );
        let AbortState::Armed(handler) = previous else {
            panic!("expected an armed abort");
        };
        drop(registration);
        handler();
        assert!(matches!(
            *budget.shared.abort.lock().unwrap(),
            AbortState::Requested
        ));
    }

    #[test]
    fn rollback_preserves_an_earlier_commit() {
        let budget = Budget::new(Duration::from_secs(1));
        budget.commit(|| Ok::<_, BudgetError>(())).unwrap();
        budget.rolled_back();
        assert_eq!(budget.cancel(), MutationOutcomeState::Committed);
        assert_eq!(budget.failure_code(), Some("mutation_outcome_unknown"));
    }
}
