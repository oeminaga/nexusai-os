;; Entry point for a Rattle program that never reads its arguments.
;; rattle-wasm's `_start` returns the status; WASI wants proc_exit.
(module
  (import "app" "memory" (memory 1))
  (import "app" "_start" (func $main (result i32)))
  (import "wasi_snapshot_preview1" "proc_exit" (func $proc_exit (param i32)))
  (export "memory" (memory 0))
  (func (export "_start")
    (call $proc_exit (i32.and (call $main) (i32.const 255)))))
