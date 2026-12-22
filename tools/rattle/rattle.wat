;; `rattle.*`: what rattle-wasm asks of its host besides system calls.
;; Statuses are the ones its own hosts report: 132 abort, 133 trap.
(module
  (import "app" "memory" (memory 1))
  (import "wasi_snapshot_preview1" "fd_write" (func $fd_write (param i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "proc_exit" (func $proc_exit (param i32)))
  (func $say (param $p i32) (param $n i32)
    (i32.store (i32.const 1024) (local.get $p))
    (i32.store (i32.const 1028) (local.get $n))
    (drop (call $fd_write (i32.const 2) (i32.const 1024) (i32.const 1) (i32.const 1032))))

  ;; Kind 0 follows a panic message that is already out. The others are silent
  ;; upstream, so say which: "rattle: stack\n" / "heap\n" / "limit\n".
  ;; Written with stores: a data segment here would become part of the app's
  ;; memory image.
  (func (export "abort") (param $kind i32)
    (if (local.get $kind) (then
      (i64.store (i32.const 1056) (i64.const 0x203a656c74746172)) ;; "rattle: "
      (i64.store (i32.const 1064) (i64.const 0x00000a74696d696c)) ;; "limit\n"
      (if (i32.eq (local.get $kind) (i32.const 1))
        (then (i64.store (i32.const 1064) (i64.const 0x00000a6b63617473)))) ;; "stack\n"
      (if (i32.eq (local.get $kind) (i32.const 2))
        (then (i64.store (i32.const 1064) (i64.const 0x0000000a70616568)))) ;; "heap\n"
      (call $say (i32.const 1056) (select (i32.const 13) (i32.const 14) (i32.eq (local.get $kind) (i32.const 2))))))
    (call $proc_exit (i32.const 132)) (unreachable))
  (func (export "trap") (param $p i32) (param $n i32)
    (call $say (local.get $p) (local.get $n))
    (call $proc_exit (i32.const 133)) (unreachable))

  ;; Exact remainder with the sign of the dividend (C fmod): shift and
  ;; subtract on the significands, so no rounding at any size.
  (func (export "remainder") (param $x f64) (param $y f64) (result f64)
    (local $a i64) (local $b i64) (local $sign i64) (local $ea i64) (local $eb i64)
    (local.set $a (i64.reinterpret_f64 (local.get $x)))
    (local.set $sign (i64.and (local.get $a) (i64.const 0x8000000000000000)))
    (local.set $a (i64.and (local.get $a) (i64.const 0x7fffffffffffffff)))
    (local.set $b (i64.and (i64.reinterpret_f64 (local.get $y)) (i64.const 0x7fffffffffffffff)))
    (if (i32.or (i32.or (i64.eqz (local.get $b))
                        (i64.gt_u (local.get $b) (i64.const 0x7ff0000000000000)))
                (i64.ge_u (local.get $a) (i64.const 0x7ff0000000000000)))
      (then (return (f64.const nan))))
    (if (i64.lt_u (local.get $a) (local.get $b)) (then (return (local.get $x))))
    (local.set $ea (i64.shr_u (local.get $a) (i64.const 52)))
    (local.set $eb (i64.shr_u (local.get $b) (i64.const 52)))
    (local.set $a (i64.and (local.get $a) (i64.const 0xfffffffffffff)))
    (local.set $b (i64.and (local.get $b) (i64.const 0xfffffffffffff)))
    ;; subnormals keep exponent 1 and no hidden bit
    (if (i64.eqz (local.get $ea)) (then (local.set $ea (i64.const 1)))
      (else (local.set $a (i64.or (local.get $a) (i64.const 0x10000000000000)))))
    (if (i64.eqz (local.get $eb)) (then (local.set $eb (i64.const 1)))
      (else (local.set $b (i64.or (local.get $b) (i64.const 0x10000000000000)))))
    ;; a subnormal divisor may be small: reduce first, so a < b holds below
    (local.set $a (i64.rem_u (local.get $a) (local.get $b)))
    (block $done
      (loop $next
        (br_if $done (i64.le_s (local.get $ea) (local.get $eb)))
        (local.set $a (i64.shl (local.get $a) (i64.const 1)))
        (if (i64.ge_u (local.get $a) (local.get $b))
          (then (local.set $a (i64.sub (local.get $a) (local.get $b)))))
        (local.set $ea (i64.sub (local.get $ea) (i64.const 1)))
        (br $next)))
    (if (i64.eqz (local.get $a)) (then (return (f64.reinterpret_i64 (local.get $sign)))))
    ;; normalise back
    (block $normal
      (loop $up
        (br_if $normal (i64.ge_u (local.get $a) (i64.const 0x10000000000000)))
        (br_if $normal (i64.le_s (local.get $ea) (i64.const 1)))
        (local.set $a (i64.shl (local.get $a) (i64.const 1)))
        (local.set $ea (i64.sub (local.get $ea) (i64.const 1)))
        (br $up)))
    (if (i64.ge_u (local.get $a) (i64.const 0x10000000000000))
      (then (local.set $a (i64.or (i64.and (local.get $a) (i64.const 0xfffffffffffff))
                                  (i64.shl (local.get $ea) (i64.const 52))))))
    (f64.reinterpret_i64 (i64.or (local.get $a) (local.get $sign)))))
