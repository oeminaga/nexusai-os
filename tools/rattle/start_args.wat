;; Entry point for a Rattle program that reads its arguments.
;; Upstream's std::env reads six u64 at `rattle_inputs`:
;;   strings of argv: start, end (= environment strings start), end,
;;   argv pointer array: start, end (= envp start), end.
;; The environment is always empty, as for every app in the sandbox.
(module
  (import "app" "memory" (memory 1))
  (import "app" "_start" (func $main (result i32)))
  (import "app" "rattle_map" (func $map (param i64) (result i64)))
  (import "app" "rattle_inputs" (global $inputs i32))
  (import "wasi_snapshot_preview1" "args_sizes_get" (func $args_sizes (param i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "args_get" (func $args_get (param i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "proc_exit" (func $proc_exit (param i32)))
  (export "memory" (memory 0))
  (func $put (param $slot i32) (param $value i32)
    (i64.store (i32.add (global.get $inputs) (i32.shl (local.get $slot) (i32.const 3)))
               (i64.extend_i32_u (local.get $value))))
  (func $set_arguments
    (local $argc i32) (local $size i32) (local $base i32)
    (local $argv i32) (local $envp i32) (local $end i32) (local $narrow i32) (local $i i32)
    (if (call $args_sizes (i32.const 1024) (i32.const 1028)) (then (return)))
    (local.set $argc (i32.load (i32.const 1024)))
    (local.set $size (i32.load (i32.const 1028)))
    ;; block: strings | argv u64[argc+1] | envp u64[1] | scratch u32[argc]
    (local.set $argv (i32.and (i32.add (local.get $size) (i32.const 7)) (i32.const -8)))
    (local.set $envp (i32.add (local.get $argv) (i32.shl (i32.add (local.get $argc) (i32.const 1)) (i32.const 3))))
    (local.set $end (i32.add (local.get $envp) (i32.const 8)))
    (local.set $base (i32.wrap_i64 (call $map (i64.extend_i32_u
      (i32.add (local.get $end) (i32.shl (local.get $argc) (i32.const 2)))))))
    (if (i32.eqz (local.get $base)) (then (return)))
    (local.set $argv (i32.add (local.get $argv) (local.get $base)))
    (local.set $envp (i32.add (local.get $envp) (local.get $base)))
    (local.set $end (i32.add (local.get $end) (local.get $base)))
    (local.set $narrow (local.get $end))
    (if (call $args_get (local.get $narrow) (local.get $base)) (then (return)))
    (block $done
      (loop $next
        (br_if $done (i32.ge_u (local.get $i) (local.get $argc)))
        (i64.store (i32.add (local.get $argv) (i32.shl (local.get $i) (i32.const 3)))
          (i64.load32_u (i32.add (local.get $narrow) (i32.shl (local.get $i) (i32.const 2)))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $next)))
    (call $put (i32.const 0) (local.get $base))
    (call $put (i32.const 1) (i32.add (local.get $base) (local.get $size)))
    (call $put (i32.const 2) (i32.add (local.get $base) (local.get $size)))
    (call $put (i32.const 3) (local.get $argv))
    (call $put (i32.const 4) (local.get $envp))
    (call $put (i32.const 5) (local.get $end)))
  (func (export "_start")
    (call $set_arguments)
    (call $proc_exit (i32.and (call $main) (i32.const 255)))))
