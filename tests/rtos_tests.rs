#![cfg(not(target_os = "none"))]

#[path = "../src/kernel/rtos.rs"]
mod rtos;

use rtos::{Error, Rtos, TaskState, WAIT_FOREVER};

type TestRtos = Rtos<8, 4, 4, 4, 4>;

fn kernel() -> TestRtos {
    TestRtos::new(2)
}

#[test]
fn priority_preempts_and_equal_priority_round_robins() {
    let mut rtos = kernel();
    rtos.add_task(1, 1).unwrap();
    rtos.add_task(2, 1).unwrap();
    rtos.add_task(3, 2).unwrap();
    assert_eq!(rtos.select(), Some(3));
    assert_eq!(rtos.select(), Some(3));
    rtos.set_priority(3, 0).unwrap();
    rtos.save_running();
    assert_eq!(rtos.select(), Some(1));
    rtos.save_running();
    assert_eq!(rtos.select(), Some(2));
    rtos.save_running();
    assert_eq!(rtos.select(), Some(1));
}

#[test]
fn time_slice_rotates_only_ready_equals() {
    let mut rtos = kernel();
    rtos.add_task(1, 1).unwrap();
    rtos.add_task(2, 1).unwrap();
    rtos.add_task(3, 2).unwrap();
    assert_eq!(rtos.select(), Some(3));
    rtos.on_tick(1);
    assert_eq!(rtos.select(), Some(3));
    rtos.on_tick(2);
    assert_eq!(rtos.select(), Some(3));
}

#[test]
fn queue_passes_messages_and_wakes_blocked_receiver() {
    let mut rtos = kernel();
    rtos.add_task(1, 1).unwrap();
    rtos.add_task(2, 2).unwrap();
    let queue = rtos.queue_create(2).unwrap();
    assert_eq!(rtos.queue_receive(1, queue, 0, WAIT_FOREVER), Ok(None));
    assert_eq!(rtos.state(1), Some(TaskState::Blocked));
    rtos.queue_send(2, queue, 0x1234, 0, 0).unwrap();
    assert_eq!(rtos.state(1), Some(TaskState::Ready));
    assert_eq!(rtos.take_completion(1), Some(0x1234));
    assert_eq!(rtos.queue_receive(2, queue, 0, 0), Err(Error::WouldBlock));
}

#[test]
fn bounded_queue_preserves_blocked_sender_value() {
    let mut rtos = kernel();
    for id in 1..=3 {
        rtos.add_task(id, 1).unwrap();
    }
    let queue = rtos.queue_create(1).unwrap();
    rtos.queue_send(1, queue, 10, 0, 0).unwrap();
    assert_eq!(rtos.queue_send(2, queue, 20, 0, WAIT_FOREVER), Ok(None));
    assert_eq!(rtos.queue_receive(3, queue, 0, 0), Ok(Some(10)));
    assert_eq!(rtos.take_completion(2), Some(0));
    assert_eq!(rtos.queue_receive(3, queue, 0, 0), Ok(Some(20)));
}

#[test]
fn waits_time_out_once_and_nonblocking_calls_do_not_block() {
    let mut rtos = kernel();
    rtos.add_task(1, 1).unwrap();
    let queue = rtos.queue_create(1).unwrap();
    assert_eq!(rtos.queue_receive(1, queue, 0, 0), Err(Error::WouldBlock));
    assert_eq!(rtos.queue_receive(1, queue, 4, 3), Ok(None));
    rtos.on_tick(6);
    assert_eq!(rtos.state(1), Some(TaskState::Blocked));
    rtos.on_tick(7);
    assert_eq!(rtos.state(1), Some(TaskState::Ready));
    assert_eq!(rtos.take_completion(1), Some(Error::Timeout.errno()));
    assert_eq!(rtos.take_completion(1), None);
}

#[test]
fn notification_wait_preserves_value_and_clears_selected_bits() {
    let mut rtos = kernel();
    rtos.add_task(1, 1).unwrap();
    rtos.add_task(2, 1).unwrap();
    assert_eq!(rtos.notify_wait(1, 0x3, 0, WAIT_FOREVER), Ok(None));
    rtos.notify(1, 0x1, 9).unwrap();
    assert_eq!(rtos.take_completion(1), Some(9));
    rtos.notify(1, 0x3, 2).unwrap();
    assert_eq!(rtos.notify_wait(1, 0x1, 0, 0), Ok(Some(2)));
    rtos.notify(1, 0x2, 1).unwrap();
    assert_eq!(rtos.notify_wait(1, 0x2, 0, 0), Ok(Some(1)));
}

#[test]
fn recursive_mutex_unlocks_only_at_outermost_release() {
    let mut rtos = kernel();
    rtos.add_task(1, 1).unwrap();
    rtos.add_task(2, 1).unwrap();
    let mutex = rtos.mutex_create().unwrap();
    rtos.mutex_lock(1, mutex, 0, 0).unwrap();
    rtos.mutex_lock(1, mutex, 0, 0).unwrap();
    assert_eq!(rtos.mutex_lock(2, mutex, 0, WAIT_FOREVER), Ok(None));
    rtos.mutex_unlock(1, mutex).unwrap();
    assert_eq!(rtos.state(2), Some(TaskState::Blocked));
    assert_eq!(rtos.mutex_unlock(2, mutex), Err(Error::NotOwner));
    rtos.mutex_unlock(1, mutex).unwrap();
    assert_eq!(rtos.state(2), Some(TaskState::Ready));
}

#[test]
fn mutex_inherits_and_restores_priority_including_nested_locks() {
    let mut rtos = kernel();
    rtos.add_task(1, 1).unwrap();
    rtos.add_task(2, 5).unwrap();
    rtos.add_task(3, 7).unwrap();
    let outer = rtos.mutex_create().unwrap();
    let inner = rtos.mutex_create().unwrap();
    rtos.mutex_lock(1, outer, 0, 0).unwrap();
    rtos.mutex_lock(2, inner, 0, 0).unwrap();
    assert_eq!(rtos.mutex_lock(2, outer, 0, WAIT_FOREVER), Ok(None));
    assert_eq!(rtos.priority(1), Some((1, 5)));
    assert_eq!(rtos.mutex_lock(3, inner, 0, WAIT_FOREVER), Ok(None));
    assert_eq!(rtos.priority(2), Some((5, 7)));
    assert_eq!(rtos.priority(1), Some((1, 7)));
    rtos.mutex_unlock(2, inner).unwrap();
    assert_eq!(rtos.priority(2), Some((5, 5)));
    assert_eq!(rtos.priority(1), Some((1, 5)));
    rtos.mutex_unlock(3, inner).unwrap();
    assert_eq!(rtos.priority(1), Some((1, 5)));
    rtos.mutex_unlock(1, outer).unwrap();
    assert_eq!(rtos.priority(1), Some((1, 1)));
}

#[test]
fn binary_and_counting_semaphores_wake_highest_priority() {
    let mut rtos = kernel();
    rtos.add_task(1, 1).unwrap();
    rtos.add_task(2, 4).unwrap();
    rtos.add_task(3, 1).unwrap();
    let sem = rtos.semaphore_create(1, 1).unwrap();
    rtos.semaphore_take(1, sem, 0, 0).unwrap();
    assert_eq!(rtos.semaphore_give(sem), Ok(()));
    assert_eq!(rtos.semaphore_give(sem), Err(Error::Limit));
    rtos.semaphore_take(1, sem, 0, 0).unwrap();
    assert_eq!(rtos.semaphore_take(2, sem, 0, WAIT_FOREVER), Ok(None));
    assert_eq!(rtos.semaphore_take(3, sem, 0, WAIT_FOREVER), Ok(None));
    rtos.semaphore_give(sem).unwrap();
    assert_eq!(rtos.state(2), Some(TaskState::Ready));
    assert_eq!(rtos.state(3), Some(TaskState::Blocked));
}

#[test]
fn one_shot_and_periodic_timers_notify_without_callbacks() {
    let mut rtos = kernel();
    rtos.add_task(1, 1).unwrap();
    rtos.add_task(2, 1).unwrap();
    let once = rtos.timer_create(1, 1, 4).unwrap();
    let periodic = rtos.timer_create(2, 2, 7).unwrap();
    rtos.timer_start(once, 0, 3, 0).unwrap();
    rtos.timer_start(periodic, 0, 2, 2).unwrap();
    rtos.on_tick(2);
    assert_eq!(rtos.notify_wait(2, 2, 0, 0), Ok(Some(7)));
    rtos.on_tick(3);
    assert_eq!(rtos.notify_wait(1, 1, 0, 0), Ok(Some(4)));
    rtos.on_tick(8);
    assert_eq!(rtos.notify_wait(2, 2, 0, 0), Ok(Some(21)));
    rtos.timer_stop(periodic).unwrap();
    rtos.on_tick(20);
    assert_eq!(rtos.notify_wait(2, 2, 0, 0), Err(Error::WouldBlock));
}

#[test]
fn task_capacity_and_removal_are_bounded() {
    let mut rtos = kernel();
    for id in 0..8 {
        rtos.add_task(id, 1).unwrap();
    }
    assert_eq!(rtos.add_task(9, 1), Err(Error::TableFull));
    rtos.remove_task(3);
    rtos.add_task(9, 1).unwrap();
    assert_eq!(rtos.state(3), None);
    assert_eq!(rtos.state(9), Some(TaskState::Ready));
}

#[test]
fn equal_priority_tasks_rotate_when_quantum_expires() {
    let mut rtos = kernel();
    rtos.add_task(1, 1).unwrap();
    rtos.add_task(2, 1).unwrap();
    assert_eq!(rtos.select(), Some(1));
    rtos.on_tick(1);
    assert_eq!(rtos.select(), Some(1));
    rtos.on_tick(2);
    assert_eq!(rtos.select(), Some(2));
}

#[test]
fn timeout_removes_stale_queue_waiter_before_pid_reuse() {
    let mut rtos = kernel();
    rtos.add_task(1, 1).unwrap();
    rtos.add_task(2, 1).unwrap();
    let first = rtos.queue_create(1).unwrap();
    let second = rtos.queue_create(1).unwrap();
    assert_eq!(rtos.queue_receive(1, first, 0, 1), Ok(None));
    rtos.on_tick(1);
    assert_eq!(rtos.take_completion(1), Some(Error::Timeout.errno()));
    rtos.remove_task(1);
    rtos.add_task(1, 1).unwrap();
    assert_eq!(rtos.queue_receive(1, second, 1, WAIT_FOREVER), Ok(None));
    rtos.queue_send(2, first, 0x1111, 1, 0).unwrap();
    assert_eq!(rtos.state(1), Some(TaskState::Blocked));
    rtos.queue_send(2, second, 0x2222, 1, 0).unwrap();
    assert_eq!(rtos.take_completion(1), Some(0x2222));
}

#[test]
fn periodic_timer_at_tick_saturation_stops_instead_of_looping() {
    let mut rtos = kernel();
    rtos.add_task(1, 1).unwrap();
    let timer = rtos.timer_create(1, 1, 1).unwrap();
    rtos.timer_start(timer, u64::MAX - 1, 1, 1).unwrap();
    rtos.on_tick(u64::MAX);
    assert_eq!(rtos.notify_wait(1, 1, u64::MAX, 0), Ok(Some(1)));
    assert_eq!(rtos.notify_wait(1, 1, u64::MAX, 0), Err(Error::WouldBlock));
    assert_eq!(rtos.timer_stop(timer), Ok(()));
}

#[test]
fn sleep_yield_and_cancel_have_defined_completion() {
    let mut rtos = kernel();
    rtos.add_task(1, 1).unwrap();
    assert_eq!(rtos.select(), Some(1));
    assert_eq!(rtos.running(), Some(1));
    assert_eq!(rtos.sleep(1, 0, 2), Ok(None));
    rtos.save_running();
    assert_eq!(rtos.select(), None);
    rtos.cancel_wait(1);
    assert_eq!(rtos.take_completion(1), Some(Error::WouldBlock.errno()));
    assert_eq!(rtos.select(), Some(1));
    rtos.yield_current();
    assert_eq!(rtos.select(), Some(1));
    assert_eq!(rtos.sleep(1, 3, 2), Ok(None));
    rtos.on_tick(5);
    assert_eq!(rtos.take_completion(1), Some(Error::Timeout.errno()));
}

#[test]
fn direct_receiver_handoff_never_duplicates_values() {
    let mut rtos = kernel();
    rtos.add_task(1, 1).unwrap();
    rtos.add_task(2, 1).unwrap();
    let queue = rtos.queue_create(1).unwrap();
    rtos.queue_send(1, queue, 0x10, 0, 0).unwrap();
    assert_eq!(rtos.queue_send(1, queue, 0x11, 0, WAIT_FOREVER), Ok(None));
    assert_eq!(rtos.queue_receive(2, queue, 0, 0), Ok(Some(0x10)));
    assert_eq!(rtos.take_completion(1), Some(0));
    assert_eq!(rtos.queue_receive(2, queue, 0, 0), Ok(Some(0x11)));
    assert_eq!(rtos.queue_receive(2, queue, 0, WAIT_FOREVER), Ok(None));
    rtos.queue_send(1, queue, 0x12, 0, 0).unwrap();
    assert_eq!(rtos.take_completion(2), Some(0x12));
    assert_eq!(rtos.queue_receive(2, queue, 0, 0), Err(Error::WouldBlock));
    assert_eq!(rtos.queue_receive(2, queue, 0, WAIT_FOREVER), Ok(None));
    rtos.queue_send(1, queue, 0x13, 0, 0).unwrap();
    assert_eq!(rtos.take_completion(2), Some(0x13));
    assert_eq!(rtos.queue_receive(2, queue, 0, 0), Err(Error::WouldBlock));
}

#[test]
fn process_wait_wakes_with_exit_status_once() {
    let mut rtos = kernel();
    rtos.add_task(1, 1).unwrap();
    rtos.add_task(2, 1).unwrap();
    assert_eq!(rtos.wait_task(1, 2, 0, WAIT_FOREVER), Ok(None));
    rtos.exit_task(2, 42);
    assert_eq!(rtos.state(1), Some(TaskState::Ready));
    assert_eq!(rtos.take_completion(1), Some(42));
    assert_eq!(rtos.wait_task(1, 2, 0, 0), Err(Error::InvalidTask));
    assert_eq!(rtos.take_exit_status(2), None);
}

#[test]
fn process_wait_nonblocking_reports_live_and_exited_tasks() {
    let mut rtos = kernel();
    rtos.add_task(1, 1).unwrap();
    rtos.add_task(2, 1).unwrap();
    assert_eq!(rtos.wait_task(1, 2, 0, 0), Err(Error::WouldBlock));
    rtos.exit_task(2, -7);
    assert_eq!(rtos.wait_task(1, 2, 0, 0), Ok(Some(-7)));
}

#[test]
fn mutex_cycle_is_refused_as_deadlock() {
    let mut rtos = kernel();
    rtos.add_task(1, 1).unwrap();
    rtos.add_task(2, 1).unwrap();
    let first = rtos.mutex_create().unwrap();
    let second = rtos.mutex_create().unwrap();
    rtos.mutex_lock(1, first, 0, 0).unwrap();
    rtos.mutex_lock(2, second, 0, 0).unwrap();
    assert_eq!(rtos.mutex_lock(2, first, 0, WAIT_FOREVER), Ok(None));
    assert_eq!(
        rtos.mutex_lock(1, second, 0, WAIT_FOREVER),
        Err(Error::Deadlock)
    );
    assert_eq!(rtos.state(1), Some(TaskState::Ready));
    assert_eq!(rtos.state(2), Some(TaskState::Blocked));
}
