;; Linux-shaped system calls of rattle-wasm (`sys.*`, every value an i64, a
;; negative result is -errno) over the WASI calls the kernel implements.
;; The build tool reads the export names below: they ARE the supported list.
;; Bytes 1024..1048 are scratch: rattle-wasm leaves the first page unused.
(module
  (import "app" "memory" (memory 1))
  (import "wasi_snapshot_preview1" "fd_write" (func $fd_write (param i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_read" (func $fd_read (param i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "clock_time_get" (func $clock (param i32 i64 i32) (result i32)))
  (import "wasi_snapshot_preview1" "random_get" (func $random (param i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "sched_yield" (func $yield (result i32)))
  (import "wasi_snapshot_preview1" "proc_exit" (func $proc_exit (param i32)))

  ;; WASI errno -> -errno of Linux
  (func $error (param $e i32) (result i64)
    (if (i32.eq (local.get $e) (i32.const 2)) (then (return (i64.const -13))))   ;; EACCES
    (if (i32.eq (local.get $e) (i32.const 8)) (then (return (i64.const -9))))    ;; EBADF
    (if (i32.eq (local.get $e) (i32.const 21)) (then (return (i64.const -14))))  ;; EFAULT
    (if (i32.eq (local.get $e) (i32.const 28)) (then (return (i64.const -22))))  ;; EINVAL
    (if (i32.eq (local.get $e) (i32.const 52)) (then (return (i64.const -38))))  ;; ENOSYS
    (if (i32.eq (local.get $e) (i32.const 76)) (then (return (i64.const -1))))   ;; EPERM
    (i64.const -5))                                                              ;; EIO

  ;; One buffer for fd_read / fd_write at 1024, byte count at 1032.
  (func $buffer (param $p i64) (param $n i64)
    (i32.store (i32.const 1024) (i32.wrap_i64 (local.get $p)))
    (i32.store (i32.const 1028) (i32.wrap_i64 (local.get $n)))
    (i32.store (i32.const 1032) (i32.const 0)))
  (func $moved (param $e i32) (result i64)
    (if (result i64) (local.get $e)
      (then (call $error (local.get $e)))
      (else (i64.load32_u (i32.const 1032)))))

  (func $write (export "write") (param $fd i64) (param $p i64) (param $n i64) (result i64)
    (call $buffer (local.get $p) (local.get $n))
    (call $moved (call $fd_write (i32.wrap_i64 (local.get $fd)) (i32.const 1024) (i32.const 1) (i32.const 1032))))
  ;; panic messages: all of it or nothing more to do, the program is ending
  (func (export "report") (param $p i64) (param $n i64) (result i64)
    (call $write (i64.const 2) (local.get $p) (local.get $n)))
  (func (export "read") (param $fd i64) (param $p i64) (param $n i64) (result i64)
    (call $buffer (local.get $p) (local.get $n))
    (call $moved (call $fd_read (i32.wrap_i64 (local.get $fd)) (i32.const 1024) (i32.const 1) (i32.const 1032))))

  ;; CLOCK_REALTIME (0) and its coarse form (5) are the wall clock, which the
  ;; kernel refuses while it is unset. CPU clocks (2, 3) do not exist here.
  (func (export "clock_gettime") (param $id i64) (param $p i64) (result i64)
    (local $e i32) (local $t i64)
    (if (i32.or (i64.eq (local.get $id) (i64.const 2)) (i64.eq (local.get $id) (i64.const 3)))
      (then (return (i64.const -22))))
    (local.set $e (call $clock
      (i32.eqz (i32.or (i64.eqz (local.get $id)) (i64.eq (local.get $id) (i64.const 5))))
      (i64.const 1) (i32.const 1040)))
    (if (local.get $e) (then (return (call $error (local.get $e)))))
    (local.set $t (i64.load (i32.const 1040)))
    (i64.store (i32.wrap_i64 (local.get $p)) (i64.div_u (local.get $t) (i64.const 1000000000)))
    (i64.store offset=8 (i32.wrap_i64 (local.get $p)) (i64.rem_u (local.get $t) (i64.const 1000000000)))
    (i64.const 0))

  ;; The sandbox has no sleep: wait on the monotonic clock. Fuel slices keep
  ;; Ctrl-C and the time limit working meanwhile.
  (func (export "nanosleep") (param $p i64) (param $rest i64) (result i64)
    (local $e i32) (local $start i64) (local $length i64)
    (local.set $length (i64.add
      (i64.mul (i64.load (i32.wrap_i64 (local.get $p))) (i64.const 1000000000))
      (i64.load offset=8 (i32.wrap_i64 (local.get $p)))))
    (local.set $e (call $clock (i32.const 1) (i64.const 1) (i32.const 1040)))
    (if (local.get $e) (then (return (call $error (local.get $e)))))
    (local.set $start (i64.load (i32.const 1040)))
    (loop $wait
      (drop (call $yield))
      (local.set $e (call $clock (i32.const 1) (i64.const 1) (i32.const 1040)))
      (if (local.get $e) (then (return (call $error (local.get $e)))))
      (br_if $wait (i64.lt_u (i64.sub (i64.load (i32.const 1040)) (local.get $start)) (local.get $length))))
    (i64.const 0))

  (func (export "getrandom") (param $p i64) (param $n i64) (param $flags i64) (result i64)
    (local $e i32)
    (local.set $e (call $random (i32.wrap_i64 (local.get $p)) (i32.wrap_i64 (local.get $n))))
    (if (result i64) (local.get $e)
      (then (call $error (local.get $e)))
      (else (local.get $n))))

  (func (export "sched_yield") (result i64) (drop (call $yield)) (i64.const 0))
  ;; ENOTTY: output is a console the app cannot measure or configure
  (func (export "ioctl_tiocgwinsz") (param i64 i64 i64) (result i64) (i64.const -25))
  (func (export "ioctl_tcgets") (param i64 i64 i64) (result i64) (i64.const -25))

  (func $exit (export "exit_group") (param $status i64) (result i64)
    (call $proc_exit (i32.and (i32.wrap_i64 (local.get $status)) (i32.const 255)))
    (unreachable))
  (func (export "exit") (param $status i64) (result i64) (call $exit (local.get $status))))
