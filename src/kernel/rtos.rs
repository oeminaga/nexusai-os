//! Fixed-capacity RTOS policy shared by EL0 tasks and host tests.
//!
//! Higher numeric priorities win. Every operation is bounded by the task or
//! object table size, uses no heap, and leaves callback execution to the caller:
//! an expired software timer directly notifies its destination task, making it
//! safe to advance from the timer interrupt without running arbitrary EL1 code.

pub type TaskId = u16;
pub type ObjectId = u8;
pub type Ticks = u64;

pub const NO_TASK: TaskId = TaskId::MAX;
pub const WAIT_FOREVER: Ticks = Ticks::MAX;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TaskState {
    Ready,
    Running,
    Blocked,
    Dead,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Wait {
    QueueSend(ObjectId),
    QueueReceive(ObjectId),
    Notification(u32),
    Mutex(ObjectId),
    Semaphore(ObjectId),
    Process(TaskId),
    Sleep,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidTask,
    InvalidObject,
    TableFull,
    WouldBlock,
    Timeout,
    NotOwner,
    Limit,
    Deadlock,
}

impl Error {
    pub const fn errno(self) -> i64 {
        match self {
            Self::InvalidTask | Self::InvalidObject => -22,
            Self::TableFull | Self::Limit => -28,
            Self::WouldBlock => -11,
            Self::Timeout => -110,
            Self::NotOwner => -1,
            Self::Deadlock => -35,
        }
    }
}

#[derive(Copy, Clone)]
struct Task {
    id: TaskId,
    state: TaskState,
    base_priority: u8,
    effective_priority: u8,
    wait: Option<Wait>,
    deadline: Ticks,
    wait_value: u32,
    completion: Option<i64>,
    notification_bits: u32,
    notification_value: u32,
}

impl Task {
    const fn empty() -> Self {
        Self {
            id: NO_TASK,
            state: TaskState::Dead,
            base_priority: 0,
            effective_priority: 0,
            wait: None,
            deadline: 0,
            wait_value: 0,
            completion: None,
            notification_bits: 0,
            notification_value: 0,
        }
    }
}

#[derive(Copy, Clone)]
struct WaitList<const T: usize> {
    tasks: [TaskId; T],
}

impl<const T: usize> WaitList<T> {
    const fn new() -> Self {
        Self {
            tasks: [NO_TASK; T],
        }
    }

    fn push(&mut self, task: TaskId) -> Result<(), Error> {
        let Some(slot) = self.tasks.iter_mut().find(|id| **id == NO_TASK) else {
            return Err(Error::TableFull);
        };
        *slot = task;
        Ok(())
    }

    fn pop_best(&mut self, tasks: &[Task; T]) -> Option<TaskId> {
        let mut best: Option<(usize, u8, TaskId)> = None;
        for (index, id) in self.tasks.iter().copied().enumerate() {
            let Some(task) = tasks.iter().find(|task| task.id == id) else {
                continue;
            };
            if task.state != TaskState::Blocked {
                continue;
            }
            if best.is_none_or(|(_, priority, _)| task.effective_priority > priority) {
                best = Some((index, task.effective_priority, id));
            }
        }
        if let Some((index, _, id)) = best {
            self.tasks[index] = NO_TASK;
            Some(id)
        } else {
            None
        }
    }

    fn remove(&mut self, id: TaskId) {
        for slot in &mut self.tasks {
            if *slot == id {
                *slot = NO_TASK;
            }
        }
    }
}

#[derive(Copy, Clone)]
struct Queue<const Q: usize, const T: usize> {
    used: bool,
    values: [u32; Q],
    capacity: usize,
    head: usize,
    len: usize,
    receivers: WaitList<T>,
    senders: WaitList<T>,
}

impl<const Q: usize, const T: usize> Queue<Q, T> {
    const fn empty() -> Self {
        Self {
            used: false,
            values: [0; Q],
            capacity: 0,
            head: 0,
            len: 0,
            receivers: WaitList::new(),
            senders: WaitList::new(),
        }
    }
}

#[derive(Copy, Clone)]
struct Mutex<const T: usize> {
    used: bool,
    owner: TaskId,
    recursion: u16,
    waiters: WaitList<T>,
}

impl<const T: usize> Mutex<T> {
    const fn empty() -> Self {
        Self {
            used: false,
            owner: NO_TASK,
            recursion: 0,
            waiters: WaitList::new(),
        }
    }
}

#[derive(Copy, Clone)]
struct Semaphore<const T: usize> {
    used: bool,
    count: u32,
    maximum: u32,
    waiters: WaitList<T>,
}

impl<const T: usize> Semaphore<T> {
    const fn empty() -> Self {
        Self {
            used: false,
            count: 0,
            maximum: 0,
            waiters: WaitList::new(),
        }
    }
}

#[derive(Copy, Clone)]
struct SoftwareTimer {
    used: bool,
    active: bool,
    periodic: bool,
    period: Ticks,
    deadline: Ticks,
    destination: TaskId,
    bits: u32,
    value: u32,
}

impl SoftwareTimer {
    const fn empty() -> Self {
        Self {
            used: false,
            active: false,
            periodic: false,
            period: 0,
            deadline: 0,
            destination: NO_TASK,
            bits: 0,
            value: 0,
        }
    }
}

pub struct Rtos<const T: usize, const Q: usize, const M: usize, const S: usize, const N: usize> {
    tasks: [Task; T],
    queues: [Queue<N, T>; Q],
    mutexes: [Mutex<T>; M],
    semaphores: [Semaphore<T>; S],
    timers: [SoftwareTimer; T],
    exited: [TaskId; T],
    exit_status: [i64; T],
    running: Option<TaskId>,
    cursor: usize,
    now: Ticks,
    time_slice: Ticks,
    quantum_left: Ticks,
}

impl<const T: usize, const Q: usize, const M: usize, const S: usize, const N: usize>
    Rtos<T, Q, M, S, N>
{
    pub const fn new(time_slice: Ticks) -> Self {
        Self {
            tasks: [const { Task::empty() }; T],
            queues: [const { Queue::empty() }; Q],
            mutexes: [const { Mutex::empty() }; M],
            semaphores: [const { Semaphore::empty() }; S],
            timers: [const { SoftwareTimer::empty() }; T],
            exited: [NO_TASK; T],
            exit_status: [0; T],
            running: None,
            cursor: 0,
            now: 0,
            time_slice,
            quantum_left: time_slice,
        }
    }

    pub fn add_task(&mut self, id: TaskId, priority: u8) -> Result<(), Error> {
        if id == NO_TASK {
            return Err(Error::InvalidTask);
        }
        if self
            .tasks
            .iter()
            .any(|task| task.id == id && task.state != TaskState::Dead)
        {
            return Err(Error::InvalidTask);
        }
        let Some(slot) = self.tasks.iter_mut().find(|task| task.id == NO_TASK) else {
            return Err(Error::TableFull);
        };
        *slot = Task {
            id,
            state: TaskState::Ready,
            base_priority: priority,
            effective_priority: priority,
            ..Task::empty()
        };
        Ok(())
    }

    pub fn exit_task(&mut self, id: TaskId, status: i64) {
        if !self.exited.contains(&id) {
            if let Some(slot) = self.exited.iter_mut().find(|event| **event == NO_TASK) {
                *slot = id;
                if let Some(index) = self.exited.iter().position(|event| *event == id) {
                    self.exit_status[index] = status;
                }
            }
        }
        let mut selected: Option<(u8, TaskId)> = None;
        let waiting: [TaskId; T] = core::array::from_fn(|index| {
            let task = &self.tasks[index];
            if task.state == TaskState::Blocked && task.wait == Some(Wait::Process(id)) {
                if selected.is_none_or(|(priority, _)| task.effective_priority > priority) {
                    selected = Some((task.effective_priority, task.id));
                }
                task.id
            } else {
                NO_TASK
            }
        });
        if let Some((_, waiter)) = selected {
            let _ = self.take_exit_status(id);
            self.wake(waiter, status);
        }
        for waiter in waiting {
            if waiter != NO_TASK && Some(waiter) != selected.map(|(_, id)| id) {
                self.wake(waiter, Error::InvalidTask.errno());
            }
        }
        self.remove_task(id);
    }

    pub fn take_exit_status(&mut self, id: TaskId) -> Option<i64> {
        let index = self.exited.iter().position(|event| *event == id)?;
        self.exited[index] = NO_TASK;
        Some(self.exit_status[index])
    }

    pub fn wait_task(
        &mut self,
        id: TaskId,
        target: TaskId,
        now: Ticks,
        timeout: Ticks,
    ) -> Result<Option<i64>, Error> {
        self.require_task(id)?;
        if id == target {
            return Err(Error::InvalidTask);
        }
        if let Some(status) = self.take_exit_status(target) {
            return Ok(Some(status));
        }
        self.require_task(target)?;
        if timeout == 0 {
            return Err(Error::WouldBlock);
        }
        self.block(id, Wait::Process(target), 0, deadline(now, timeout))?;
        Ok(None)
    }

    pub fn remove_task(&mut self, id: TaskId) {
        let tasks = self.tasks;
        let mut inherited = [NO_TASK; M];
        for (index, mutex) in self.mutexes.iter_mut().enumerate() {
            if mutex.used && mutex.owner == id {
                mutex.owner = NO_TASK;
                mutex.recursion = 0;
                if let Some(waiter) = mutex.waiters.pop_best(&tasks) {
                    mutex.owner = waiter;
                    mutex.recursion = 1;
                    inherited[index] = waiter;
                }
            }
        }
        for waiter in inherited {
            if waiter != NO_TASK {
                self.wake(waiter, 0);
            }
        }
        if let Some(task) = self.task_mut(id) {
            *task = Task::empty();
        }
        if self.running == Some(id) {
            self.running = None;
        }
        self.recompute_all_priorities();
    }

    pub fn set_priority(&mut self, id: TaskId, priority: u8) -> Result<(), Error> {
        self.task_mut(id).ok_or(Error::InvalidTask)?.base_priority = priority;
        self.recompute_all_priorities();
        Ok(())
    }

    pub fn priority(&self, id: TaskId) -> Option<(u8, u8)> {
        self.task(id)
            .map(|task| (task.base_priority, task.effective_priority))
    }

    pub fn state(&self, id: TaskId) -> Option<TaskState> {
        self.task(id).map(|task| task.state)
    }

    pub fn running(&self) -> Option<TaskId> {
        self.running
    }

    pub fn take_completion(&mut self, id: TaskId) -> Option<i64> {
        self.task_mut(id)?.completion.take()
    }

    pub fn cancel_wait(&mut self, id: TaskId) {
        if self.state(id) == Some(TaskState::Blocked) {
            self.wake(id, Error::WouldBlock.errno());
        }
    }

    pub fn save_running(&mut self) {
        if let Some(id) = self.running.take() {
            if let Some(task) = self.task_mut(id) {
                if task.state == TaskState::Running {
                    task.state = TaskState::Ready;
                }
            }
        }
    }

    pub fn yield_current(&mut self) {
        self.save_running();
        self.quantum_left = self.time_slice;
    }

    pub fn select(&mut self) -> Option<TaskId> {
        if T == 0 {
            return None;
        }
        if let Some(current) = self.running {
            if self.state(current) == Some(TaskState::Running) {
                let current_priority = self.task(current)?.effective_priority;
                let higher_ready = self.tasks.iter().any(|task| {
                    task.state == TaskState::Ready && task.effective_priority > current_priority
                });
                if !higher_ready && self.quantum_left != 0 {
                    return Some(current);
                }
                self.task_mut(current)?.state = TaskState::Ready;
            } else {
                self.running = None;
            }
        }

        let best = self
            .tasks
            .iter()
            .filter(|task| task.state == TaskState::Ready)
            .map(|task| task.effective_priority)
            .max()?;
        let mut selected = None;
        for offset in 0..T {
            let index = (self.cursor + offset) % T;
            let task = &self.tasks[index];
            if task.state == TaskState::Ready && task.effective_priority == best {
                selected = Some((index, task.id));
                break;
            }
        }
        let (index, id) = selected?;
        self.tasks[index].state = TaskState::Running;
        self.running = Some(id);
        self.cursor = (index + 1) % T;
        self.quantum_left = self.time_slice;
        Some(id)
    }

    pub fn on_tick(&mut self, now: Ticks) {
        self.now = now;
        self.expire_waits();
        self.expire_timers();
        if self.time_slice == 0 {
            return;
        }
        if self.running.is_some() {
            self.quantum_left = self.quantum_left.saturating_sub(1);
            if self.quantum_left == 0 {
                self.save_running();
            }
        }
    }

    pub fn sleep(&mut self, id: TaskId, now: Ticks, timeout: Ticks) -> Result<Option<()>, Error> {
        if timeout == 0 {
            return Err(Error::WouldBlock);
        }
        self.block(id, Wait::Sleep, 0, deadline(now, timeout))?;
        Ok(None)
    }

    pub fn queue_create(&mut self, capacity: usize) -> Result<ObjectId, Error> {
        if capacity == 0 || capacity > N {
            return Err(Error::Limit);
        }
        let Some((index, queue)) = self
            .queues
            .iter_mut()
            .enumerate()
            .find(|(_, queue)| !queue.used)
        else {
            return Err(Error::TableFull);
        };
        *queue = Queue::empty();
        queue.used = true;
        queue.capacity = capacity;
        ObjectId::try_from(index).map_err(|_| Error::TableFull)
    }

    pub fn queue_send(
        &mut self,
        id: TaskId,
        queue_id: ObjectId,
        value: u32,
        now: Ticks,
        timeout: Ticks,
    ) -> Result<Option<()>, Error> {
        self.require_task(id)?;
        let tasks = self.tasks;
        let queue = self.queue_mut(queue_id)?;
        if let Some(waiter) = queue.receivers.pop_best(&tasks) {
            self.wake(waiter, i64::from(value));
            return Ok(Some(()));
        }
        if queue.len < queue.capacity {
            let tail = (queue.head + queue.len) % queue.capacity;
            queue.values[tail] = value;
            queue.len += 1;
            return Ok(Some(()));
        }
        if timeout == 0 {
            return Err(Error::WouldBlock);
        }
        self.block(id, Wait::QueueSend(queue_id), value, deadline(now, timeout))?;
        self.queue_mut(queue_id)?.senders.push(id)?;
        Ok(None)
    }

    pub fn queue_receive(
        &mut self,
        id: TaskId,
        queue_id: ObjectId,
        now: Ticks,
        timeout: Ticks,
    ) -> Result<Option<u32>, Error> {
        self.require_task(id)?;
        let tasks = self.tasks;
        let queue = self.queue_mut(queue_id)?;
        if queue.len != 0 {
            let value = queue.values[queue.head];
            queue.head = (queue.head + 1) % queue.capacity;
            queue.len -= 1;
            if let Some(sender) = queue.senders.pop_best(&tasks) {
                let pending = tasks
                    .iter()
                    .find(|task| task.id == sender)
                    .ok_or(Error::InvalidTask)?
                    .wait_value;
                let receiver = queue.receivers.pop_best(&tasks);
                if receiver.is_none() {
                    let tail = (queue.head + queue.len) % queue.capacity;
                    queue.values[tail] = pending;
                    queue.len += 1;
                }
                self.wake(sender, 0);
                if let Some(receiver) = receiver {
                    self.wake(receiver, i64::from(pending));
                }
            }
            return Ok(Some(value));
        }
        if timeout == 0 {
            return Err(Error::WouldBlock);
        }
        self.block(id, Wait::QueueReceive(queue_id), 0, deadline(now, timeout))?;
        self.queue_mut(queue_id)?.receivers.push(id)?;
        Ok(None)
    }

    pub fn notify(&mut self, destination: TaskId, bits: u32, value: u32) -> Result<(), Error> {
        self.require_task(destination)?;
        let (wait, completion) = {
            let task = self.task_mut(destination).ok_or(Error::InvalidTask)?;
            task.notification_bits |= bits;
            task.notification_value = task.notification_value.wrapping_add(value);
            let clear = match task.wait {
                Some(Wait::Notification(clear)) => clear,
                _ => 0,
            };
            let completion = if task.state == TaskState::Blocked
                && clear != 0
                && task.notification_bits & clear != 0
            {
                task.notification_bits &= !clear;
                let value = task.notification_value;
                task.notification_value = 0;
                Some(i64::from(value))
            } else {
                None
            };
            (task.wait, completion)
        };
        if let (Some(Wait::Notification(_)), Some(completion)) = (wait, completion) {
            self.wake(destination, completion);
        }
        Ok(())
    }

    pub fn notify_wait(
        &mut self,
        id: TaskId,
        clear_bits: u32,
        now: Ticks,
        timeout: Ticks,
    ) -> Result<Option<u32>, Error> {
        self.require_task(id)?;
        if clear_bits == 0 {
            return Err(Error::Limit);
        }
        {
            let task = self.task_mut(id).ok_or(Error::InvalidTask)?;
            if task.notification_bits & clear_bits != 0 {
                task.notification_bits &= !clear_bits;
                let value = task.notification_value;
                task.notification_value = 0;
                return Ok(Some(value));
            }
        }
        if timeout == 0 {
            return Err(Error::WouldBlock);
        }
        self.block(
            id,
            Wait::Notification(clear_bits),
            0,
            deadline(now, timeout),
        )?;
        Ok(None)
    }

    pub fn mutex_create(&mut self) -> Result<ObjectId, Error> {
        let Some((index, mutex)) = self
            .mutexes
            .iter_mut()
            .enumerate()
            .find(|(_, mutex)| !mutex.used)
        else {
            return Err(Error::TableFull);
        };
        *mutex = Mutex::empty();
        mutex.used = true;
        ObjectId::try_from(index).map_err(|_| Error::TableFull)
    }

    pub fn mutex_lock(
        &mut self,
        id: TaskId,
        mutex_id: ObjectId,
        now: Ticks,
        timeout: Ticks,
    ) -> Result<Option<()>, Error> {
        self.require_task(id)?;
        let mutex = self.mutex(mutex_id)?;
        if mutex.owner == NO_TASK {
            let mutex = self.mutex_mut(mutex_id)?;
            mutex.owner = id;
            mutex.recursion = 1;
            return Ok(Some(()));
        }
        if mutex.owner == id {
            let mutex = self.mutex_mut(mutex_id)?;
            mutex.recursion = mutex.recursion.checked_add(1).ok_or(Error::Limit)?;
            return Ok(Some(()));
        }
        if self.would_deadlock(id, mutex.owner) {
            return Err(Error::Deadlock);
        }
        if timeout == 0 {
            return Err(Error::WouldBlock);
        }
        self.block(id, Wait::Mutex(mutex_id), 0, deadline(now, timeout))?;
        self.mutex_mut(mutex_id)?.waiters.push(id)?;
        self.recompute_all_priorities();
        Ok(None)
    }

    pub fn mutex_unlock(&mut self, id: TaskId, mutex_id: ObjectId) -> Result<(), Error> {
        let mutex = self.mutex(mutex_id)?;
        if mutex.owner != id {
            return Err(Error::NotOwner);
        }
        let tasks = self.tasks;
        let mutex = self.mutex_mut(mutex_id)?;
        mutex.recursion -= 1;
        if mutex.recursion != 0 {
            return Ok(());
        }
        mutex.owner = NO_TASK;
        if let Some(waiter) = mutex.waiters.pop_best(&tasks) {
            mutex.owner = waiter;
            mutex.recursion = 1;
            self.wake(waiter, 0);
        }
        self.recompute_all_priorities();
        Ok(())
    }

    pub fn semaphore_create(&mut self, initial: u32, maximum: u32) -> Result<ObjectId, Error> {
        if maximum == 0 || initial > maximum {
            return Err(Error::Limit);
        }
        let Some((index, semaphore)) = self
            .semaphores
            .iter_mut()
            .enumerate()
            .find(|(_, semaphore)| !semaphore.used)
        else {
            return Err(Error::TableFull);
        };
        *semaphore = Semaphore {
            used: true,
            count: initial,
            maximum,
            waiters: WaitList::new(),
        };
        ObjectId::try_from(index).map_err(|_| Error::TableFull)
    }

    pub fn semaphore_take(
        &mut self,
        id: TaskId,
        semaphore_id: ObjectId,
        now: Ticks,
        timeout: Ticks,
    ) -> Result<Option<()>, Error> {
        self.require_task(id)?;
        let semaphore = self.semaphore_mut(semaphore_id)?;
        if semaphore.count != 0 {
            semaphore.count -= 1;
            return Ok(Some(()));
        }
        if timeout == 0 {
            return Err(Error::WouldBlock);
        }
        self.block(id, Wait::Semaphore(semaphore_id), 0, deadline(now, timeout))?;
        self.semaphore_mut(semaphore_id)?.waiters.push(id)?;
        Ok(None)
    }

    pub fn semaphore_give(&mut self, semaphore_id: ObjectId) -> Result<(), Error> {
        let tasks = self.tasks;
        let semaphore = self.semaphore_mut(semaphore_id)?;
        if let Some(waiter) = semaphore.waiters.pop_best(&tasks) {
            self.wake(waiter, 0);
            return Ok(());
        }
        if semaphore.count == semaphore.maximum {
            return Err(Error::Limit);
        }
        semaphore.count += 1;
        Ok(())
    }

    pub fn timer_create(
        &mut self,
        destination: TaskId,
        bits: u32,
        value: u32,
    ) -> Result<ObjectId, Error> {
        self.require_task(destination)?;
        if bits == 0 {
            return Err(Error::Limit);
        }
        let Some((index, timer)) = self
            .timers
            .iter_mut()
            .enumerate()
            .find(|(_, timer)| !timer.used)
        else {
            return Err(Error::TableFull);
        };
        *timer = SoftwareTimer {
            used: true,
            destination,
            bits,
            value,
            ..SoftwareTimer::empty()
        };
        ObjectId::try_from(index).map_err(|_| Error::TableFull)
    }

    pub fn timer_start(
        &mut self,
        timer_id: ObjectId,
        now: Ticks,
        delay: Ticks,
        period: Ticks,
    ) -> Result<(), Error> {
        if delay == 0 || (period != 0 && period < delay) {
            return Err(Error::Limit);
        }
        let timer = self.timer_mut(timer_id)?;
        timer.active = true;
        timer.periodic = period != 0;
        timer.period = if period == 0 { delay } else { period };
        timer.deadline = now.saturating_add(delay);
        Ok(())
    }

    pub fn timer_stop(&mut self, timer_id: ObjectId) -> Result<(), Error> {
        self.timer_mut(timer_id)?.active = false;
        Ok(())
    }

    fn block(&mut self, id: TaskId, wait: Wait, value: u32, deadline: Ticks) -> Result<(), Error> {
        let task = self.task_mut(id).ok_or(Error::InvalidTask)?;
        if task.state == TaskState::Dead || task.state == TaskState::Blocked {
            return Err(Error::InvalidTask);
        }
        task.state = TaskState::Blocked;
        task.wait = Some(wait);
        task.wait_value = value;
        task.deadline = deadline;
        task.completion = None;
        if self.running == Some(id) {
            self.running = None;
        }
        Ok(())
    }

    fn wake(&mut self, id: TaskId, completion: i64) {
        for queue in &mut self.queues {
            queue.senders.remove(id);
            queue.receivers.remove(id);
        }
        for mutex in &mut self.mutexes {
            mutex.waiters.remove(id);
        }
        for semaphore in &mut self.semaphores {
            semaphore.waiters.remove(id);
        }
        if let Some(task) = self.task_mut(id) {
            if task.state == TaskState::Blocked {
                task.state = TaskState::Ready;
                task.wait = None;
                task.deadline = 0;
                task.wait_value = 0;
                task.completion = Some(completion);
            }
        }
    }

    fn expire_waits(&mut self) {
        let now = self.now;
        let mut expired = [NO_TASK; T];
        for (index, task) in self.tasks.iter().enumerate() {
            if task.state == TaskState::Blocked
                && task.deadline != WAIT_FOREVER
                && deadline_reached(now, task.deadline)
            {
                expired[index] = task.id;
            }
        }
        for id in expired {
            if id != NO_TASK {
                self.wake(id, Error::Timeout.errno());
                self.recompute_all_priorities();
            }
        }
    }

    fn expire_timers(&mut self) {
        let now = self.now;
        let mut fired = [(NO_TASK, 0, 0); T];
        for (index, timer) in self.timers.iter_mut().enumerate() {
            if !timer.used || !timer.active || !deadline_reached(now, timer.deadline) {
                continue;
            }
            let mut expirations = 1u32;
            if timer.periodic {
                while deadline_reached(now, timer.deadline) {
                    if timer.deadline == Ticks::MAX {
                        timer.active = false;
                        break;
                    }
                    timer.deadline = timer.deadline.saturating_add(timer.period.max(1));
                    if deadline_reached(now, timer.deadline) {
                        expirations = expirations.saturating_add(1);
                    }
                }
            } else {
                timer.active = false;
            }
            fired[index] = (
                timer.destination,
                timer.bits,
                timer.value.wrapping_mul(expirations),
            );
        }
        for (destination, bits, value) in fired {
            if destination != NO_TASK {
                let _ = self.notify(destination, bits, value);
            }
        }
    }

    fn would_deadlock(&self, id: TaskId, owner: TaskId) -> bool {
        let mut current = owner;
        for _ in 0..T {
            if current == id {
                return true;
            }
            let Some(task) = self.task(current) else {
                return false;
            };
            let Some(Wait::Mutex(mutex_id)) = task.wait else {
                return false;
            };
            let Ok(mutex) = self.mutex(mutex_id) else {
                return false;
            };
            current = mutex.owner;
        }
        false
    }

    fn recompute_all_priorities(&mut self) {
        for _ in 0..T {
            let mut changed = false;
            let snapshot = self.tasks;
            for index in 0..T {
                if snapshot[index].state == TaskState::Dead {
                    continue;
                }
                let mut priority = snapshot[index].base_priority;
                for mutex in &self.mutexes {
                    if mutex.used && mutex.owner == snapshot[index].id {
                        for waiter in mutex.waiters.tasks {
                            if let Some(task) = snapshot.iter().find(|task| task.id == waiter) {
                                if task.state == TaskState::Blocked {
                                    priority = priority.max(task.effective_priority);
                                }
                            }
                        }
                    }
                }
                if self.tasks[index].effective_priority != priority {
                    self.tasks[index].effective_priority = priority;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    fn task(&self, id: TaskId) -> Option<&Task> {
        self.tasks
            .iter()
            .find(|task| task.id == id && task.state != TaskState::Dead)
    }

    fn task_mut(&mut self, id: TaskId) -> Option<&mut Task> {
        self.tasks
            .iter_mut()
            .find(|task| task.id == id && task.state != TaskState::Dead)
    }

    fn require_task(&self, id: TaskId) -> Result<(), Error> {
        self.task(id).map(|_| ()).ok_or(Error::InvalidTask)
    }

    fn queue_mut(&mut self, id: ObjectId) -> Result<&mut Queue<N, T>, Error> {
        self.queues
            .get_mut(usize::from(id))
            .filter(|queue| queue.used)
            .ok_or(Error::InvalidObject)
    }

    fn mutex(&self, id: ObjectId) -> Result<&Mutex<T>, Error> {
        self.mutexes
            .get(usize::from(id))
            .filter(|mutex| mutex.used)
            .ok_or(Error::InvalidObject)
    }

    fn mutex_mut(&mut self, id: ObjectId) -> Result<&mut Mutex<T>, Error> {
        self.mutexes
            .get_mut(usize::from(id))
            .filter(|mutex| mutex.used)
            .ok_or(Error::InvalidObject)
    }

    fn semaphore_mut(&mut self, id: ObjectId) -> Result<&mut Semaphore<T>, Error> {
        self.semaphores
            .get_mut(usize::from(id))
            .filter(|semaphore| semaphore.used)
            .ok_or(Error::InvalidObject)
    }

    fn timer_mut(&mut self, id: ObjectId) -> Result<&mut SoftwareTimer, Error> {
        self.timers
            .get_mut(usize::from(id))
            .filter(|timer| timer.used)
            .ok_or(Error::InvalidObject)
    }
}

fn deadline(now: Ticks, timeout: Ticks) -> Ticks {
    if timeout == WAIT_FOREVER {
        WAIT_FOREVER
    } else {
        now.saturating_add(timeout)
    }
}

fn deadline_reached(now: Ticks, deadline: Ticks) -> bool {
    now.wrapping_sub(deadline) < (1u64 << 63)
}
