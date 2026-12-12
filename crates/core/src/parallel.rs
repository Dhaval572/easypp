use std::collections::VecDeque;
use std::sync::Mutex;

pub fn for_each<T: Send>(
    items: impl ExactSizeIterator<Item = T> + Send,
    jobs: usize,
    work: impl Fn(T) + Sync,
) {
    for_each_while(items, jobs, || true, work);
}

/// Stops taking new items when the predicate becomes false. In-flight work finishes.
pub fn for_each_while<T: Send>(
    items: impl ExactSizeIterator<Item = T> + Send,
    jobs: usize,
    keep_going: impl Fn() -> bool + Sync,
    work: impl Fn(T) + Sync,
) {
    let workers = jobs.max(1).min(items.len());
    let queue = Mutex::new(items);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                while keep_going() {
                    let Some(item) = queue.lock().unwrap().next() else {
                        break;
                    };
                    work(item);
                }
            });
        }
    });
}

/// Runs ready tasks as soon as their prerequisites complete. The boolean
/// reports whether every task completed successfully.
pub fn for_each_ready<T: Send>(
    tasks: Vec<(T, Vec<usize>)>,
    jobs: usize,
    work: impl Fn(T) -> bool + Sync,
) -> bool {
    TaskGraph::new(tasks).run(jobs, work)
}

/// Tasks use the input order as their index. Each prerequisite is an index
/// into that same list.
pub struct TaskGraph<T> {
    tasks: Vec<T>,
    dependents: Vec<Vec<usize>>,
    pending: Vec<usize>,
}

impl<T> TaskGraph<T> {
    pub fn new(tasks: Vec<(T, Vec<usize>)>) -> Self {
        let total = tasks.len();
        let mut dependents = vec![vec![]; total];
        let mut pending = Vec::with_capacity(total);
        let tasks = tasks
            .into_iter()
            .enumerate()
            .map(|(index, (task, prerequisites))| {
                pending.push(prerequisites.len());
                for prerequisite in prerequisites {
                    dependents[prerequisite].push(index);
                }
                task
            })
            .collect();
        Self {
            tasks,
            dependents,
            pending,
        }
    }

    pub fn tasks(&self) -> &[T] {
        &self.tasks
    }

    /// Validate the graph before the caller starts any work with side effects.
    pub fn blocked(&self) -> Vec<usize> {
        let mut pending = self.pending.clone();
        let mut ready = ready_tasks(&pending);
        while let Some(index) = ready.pop_front() {
            release_dependents(&mut pending, &mut ready, &self.dependents[index]);
        }
        pending
            .iter()
            .enumerate()
            .filter(|(_, left)| **left != 0)
            .map(|(index, _)| index)
            .collect()
    }
}

fn ready_tasks(pending: &[usize]) -> VecDeque<usize> {
    pending
        .iter()
        .enumerate()
        .filter(|(_, left)| **left == 0)
        .map(|(index, _)| index)
        .collect()
}

fn release_dependents(pending: &mut [usize], ready: &mut VecDeque<usize>, dependents: &[usize]) {
    for &next in dependents {
        pending[next] -= 1;
        if pending[next] == 0 {
            ready.push_back(next);
        }
    }
}

impl<T: Send> TaskGraph<T> {
    pub fn run(self, jobs: usize, work: impl Fn(T) -> bool + Sync) -> bool {
        let Self {
            tasks,
            dependents,
            pending,
        } = self;
        let total = tasks.len();
        let ready = ready_tasks(&pending);
        use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
        use std::sync::Condvar;

        struct Queue<T> {
            tasks: Vec<Option<T>>,
            pending: Vec<usize>,
            ready: VecDeque<usize>,
            active: usize,
            remaining: usize,
            stopped: bool,
        }

        let queue = Mutex::new(Queue {
            tasks: tasks.into_iter().map(Some).collect(),
            pending,
            ready,
            active: 0,
            remaining: total,
            stopped: false,
        });
        let wake = Condvar::new();
        std::thread::scope(|scope| {
            for _ in 0..jobs.max(1).min(total) {
                scope.spawn(|| {
                    loop {
                        let (index, task) = {
                            let mut state = queue.lock().unwrap();
                            loop {
                                if state.stopped {
                                    return;
                                }
                                if let Some(index) = state.ready.pop_front() {
                                    state.active += 1;
                                    break (index, state.tasks[index].take().unwrap());
                                }
                                if state.active == 0 {
                                    return;
                                }
                                state = wake.wait(state).unwrap();
                            }
                        };
                        let result = catch_unwind(AssertUnwindSafe(|| work(task)));
                        {
                            let mut state = queue.lock().unwrap();
                            state.active -= 1;
                            if matches!(result, Ok(true)) {
                                state.remaining -= 1;
                                let Queue { pending, ready, .. } = &mut *state;
                                release_dependents(pending, ready, &dependents[index]);
                            } else {
                                state.stopped = true;
                            }
                            wake.notify_all();
                        }
                        if let Err(panic) = result {
                            resume_unwind(panic);
                        }
                    }
                });
            }
        });
        queue.into_inner().unwrap().remaining == 0
    }
}
