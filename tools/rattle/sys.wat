;; Linux-shaped system calls of rattle-wasm (`sys.*`, every value an i64, a
;; negative result is -errno) over the WASI calls the kernel implements.
;; The build tool reads the export names below: they ARE the supported list.
;;
;; rattle-wasm leaves the first page (64 KiB) unused; the adapter keeps there:
;;   1024  scratch for one call        1088  one WASI filestat (64 bytes)
;;   1152  path A (256)                1408  path B (256)
;;   2048  32 descriptor records of 256 bytes, for fds 4..35 (the kernel's
;;         most): path length u32, listing u32 (0 = none), next entry u32,
;;         path. The kernel opens paths from the app's folder only, so a path
;;         relative to an open directory is joined to that directory's here.
;;  10240  one WASI directory listing (7168)
;;  17408  10 listings of 4608 bytes: in use u32, count u32, then entries of
;;         34 bytes: type u8, name length u8, name
(module
  (import "app" "memory" (memory 1))
  (import "wasi_snapshot_preview1" "fd_write" (func $fd_write (param i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_read" (func $fd_read (param i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "clock_time_get" (func $clock (param i32 i64 i32) (result i32)))
  (import "wasi_snapshot_preview1" "random_get" (func $random (param i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "sched_yield" (func $yield (result i32)))
  (import "wasi_snapshot_preview1" "proc_exit" (func $proc_exit (param i32)))
  (import "wasi_snapshot_preview1" "path_open" (func $path_open (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_close" (func $fd_close (param i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_seek" (func $fd_seek (param i32 i64 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_filestat_get" (func $fd_filestat (param i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "path_filestat_get" (func $path_filestat (param i32 i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "path_create_directory" (func $path_mkdir (param i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "path_remove_directory" (func $path_rmdir (param i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "path_unlink_file" (func $path_unlink (param i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "path_rename" (func $path_rename (param i32 i32 i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_readdir" (func $fd_readdir (param i32 i32 i32 i64 i32) (result i32)))

  ;; WASI errno -> -errno of Linux
  (func $error (param $e i32) (result i64)
    (if (i32.eq (local.get $e) (i32.const 2)) (then (return (i64.const -13))))   ;; EACCES
    (if (i32.eq (local.get $e) (i32.const 8)) (then (return (i64.const -9))))    ;; EBADF
    (if (i32.eq (local.get $e) (i32.const 20)) (then (return (i64.const -17))))  ;; EEXIST
    (if (i32.eq (local.get $e) (i32.const 21)) (then (return (i64.const -14))))  ;; EFAULT
    (if (i32.eq (local.get $e) (i32.const 28)) (then (return (i64.const -22))))  ;; EINVAL
    (if (i32.eq (local.get $e) (i32.const 31)) (then (return (i64.const -21))))  ;; EISDIR
    (if (i32.eq (local.get $e) (i32.const 37)) (then (return (i64.const -36))))  ;; ENAMETOOLONG
    (if (i32.eq (local.get $e) (i32.const 44)) (then (return (i64.const -2))))   ;; ENOENT
    (if (i32.eq (local.get $e) (i32.const 51)) (then (return (i64.const -28))))  ;; ENOSPC
    (if (i32.eq (local.get $e) (i32.const 52)) (then (return (i64.const -38))))  ;; ENOSYS
    (if (i32.eq (local.get $e) (i32.const 54)) (then (return (i64.const -20))))  ;; ENOTDIR
    (if (i32.eq (local.get $e) (i32.const 55)) (then (return (i64.const -39))))  ;; ENOTEMPTY
    (if (i32.eq (local.get $e) (i32.const 70)) (then (return (i64.const -29))))  ;; ESPIPE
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

  ;; ---- files: the app's own folder, `/sandbox/<name>/`, is `/` and `.` ----

  ;; 0, or -errno
  (func $done (param $e i32) (result i64)
    (if (result i64) (local.get $e) (then (call $error (local.get $e))) (else (i64.const 0))))

  ;; the record of a descriptor, 0 = none
  (func $record (param $fd i32) (result i32)
    (if (result i32) (i32.lt_u (i32.sub (local.get $fd) (i32.const 4)) (i32.const 32))
      (then (i32.add (i32.const 2048) (i32.shl (i32.sub (local.get $fd) (i32.const 4)) (i32.const 8))))
      (else (i32.const 0))))

  ;; Copy a path to $at, joined to $dir's when it is relative to an open
  ;; directory. $size may count the closing NUL. Answers the length or -errno.
  (func $path (param $at i32) (param $dir i64) (param $p i64) (param $size i64) (result i64)
    (local $from i32) (local $n i32) (local $len i32) (local $record i32)
    (local.set $from (i32.wrap_i64 (local.get $p)))
    (block $end
      (loop $next
        (br_if $end (i64.ge_u (i64.extend_i32_u (local.get $n)) (local.get $size)))
        (br_if $end (i32.eqz (i32.load8_u (i32.add (local.get $from) (local.get $n)))))
        (local.set $n (i32.add (local.get $n) (i32.const 1)))
        (br_if $next (i32.le_u (local.get $n) (i32.const 243))))
      (return (i64.const -36)))
    (if (i32.eqz (local.get $n)) (then (return (i64.const -2))))
    (if (i32.and (i32.ne (i32.load8_u (local.get $from)) (i32.const 47))
                 (i32.ne (i32.wrap_i64 (local.get $dir)) (i32.const -100)))  ;; AT_FDCWD
      (then
        (local.set $record (call $record (i32.wrap_i64 (local.get $dir))))
        (if (i32.eqz (local.get $record)) (then (return (i64.const -9))))
        (local.set $len (i32.load (local.get $record)))
        (if (i32.eqz (local.get $len)) (then (return (i64.const -9))))
        (if (i32.gt_u (i32.add (local.get $len) (local.get $n)) (i32.const 242)) (then (return (i64.const -36))))
        (memory.copy (local.get $at) (i32.add (local.get $record) (i32.const 12)) (local.get $len))
        (i32.store8 (i32.add (local.get $at) (local.get $len)) (i32.const 47))
        (local.set $len (i32.add (local.get $len) (i32.const 1)))))
    (memory.copy (i32.add (local.get $at) (local.get $len)) (local.get $from) (local.get $n))
    (i64.extend_i32_u (i32.add (local.get $len) (local.get $n))))

  (func (export "openat") (param $dir i64) (param $p i64) (param $flags i64) (param $mode i64) (param $size i64) (result i64)
    (local $f i32) (local $access i32) (local $len i64) (local $rights i64) (local $e i32) (local $fd i32) (local $record i32)
    (local.set $f (i32.wrap_i64 (local.get $flags)))
    (local.set $access (i32.and (local.get $f) (i32.const 3)))
    (if (i32.eq (local.get $access) (i32.const 3)) (then (return (i64.const -22))))
    ;; O_TMPFILE: no such thing here
    (if (i32.and (local.get $f) (i32.const 0x400000)) (then (return (i64.const -95))))
    (local.set $len (call $path (i32.const 1152) (local.get $dir) (local.get $p) (local.get $size)))
    (if (i64.lt_s (local.get $len) (i64.const 0)) (then (return (local.get $len))))
    ;; seek, tell, list, stat; the kernel looks at read (2) and write (64) only
    (local.set $rights (i64.const 0x204024))
    (if (i32.ne (local.get $access) (i32.const 1)) (then (local.set $rights (i64.or (local.get $rights) (i64.const 2)))))
    (if (local.get $access) (then (local.set $rights (i64.or (local.get $rights) (i64.const 64)))))
    (local.set $e (call $path_open (i32.const 3) (i32.const 0) (i32.const 1152) (i32.wrap_i64 (local.get $len))
      (i32.or
        (i32.or (i32.shr_u (i32.and (local.get $f) (i32.const 0x40)) (i32.const 6))         ;; O_CREAT -> 1
                (i32.shr_u (i32.and (local.get $f) (i32.const 0x10000)) (i32.const 15)))    ;; O_DIRECTORY -> 2
        (i32.or (i32.shr_u (i32.and (local.get $f) (i32.const 0x80)) (i32.const 5))         ;; O_EXCL -> 4
                (i32.shr_u (i32.and (local.get $f) (i32.const 0x200)) (i32.const 6))))      ;; O_TRUNC -> 8
      (local.get $rights) (i64.const 0)
      (i32.shr_u (i32.and (local.get $f) (i32.const 0x400)) (i32.const 10))                 ;; O_APPEND -> 1
      (i32.const 1032)))
    (if (local.get $e) (then (return (call $error (local.get $e)))))
    (local.set $fd (i32.load (i32.const 1032)))
    (local.set $record (call $record (local.get $fd)))
    (if (i32.eqz (local.get $record))
      (then (drop (call $fd_close (local.get $fd))) (return (i64.const -24))))  ;; EMFILE
    (i32.store (local.get $record) (i32.wrap_i64 (local.get $len)))
    (i64.store offset=4 align=4 (local.get $record) (i64.const 0))
    (memory.copy (i32.add (local.get $record) (i32.const 12)) (i32.const 1152) (i32.wrap_i64 (local.get $len)))
    (i64.extend_i32_u (local.get $fd)))

  ;; The kernel stores a changed file now; its error is this call's.
  (func (export "close") (param $fd i64) (result i64)
    (local $record i32)
    (local.set $record (call $record (i32.wrap_i64 (local.get $fd))))
    (if (local.get $record)
      (then
        (if (i32.load offset=4 (local.get $record))
          (then (i32.store (i32.load offset=4 (local.get $record)) (i32.const 0))))
        (i64.store align=4 (local.get $record) (i64.const 0))))
    (call $done (call $fd_close (i32.wrap_i64 (local.get $fd)))))

  (func (export "lseek") (param $fd i64) (param $offset i64) (param $from i64) (result i64)
    (local $e i32)
    (local.set $e (call $fd_seek (i32.wrap_i64 (local.get $fd)) (local.get $offset) (i32.wrap_i64 (local.get $from)) (i32.const 1040)))
    (if (result i64) (local.get $e)
      (then (call $error (local.get $e)))
      (else (i64.load (i32.const 1040)))))

  ;; st_mode of the filestat at 1088
  (func $mode (result i32) (local $type i32)
    (local.set $type (i32.load8_u (i32.const 1104)))
    (if (i32.eq (local.get $type) (i32.const 3)) (then (return (i32.const 0x41ed))))   ;; folder 0755
    (if (i32.eq (local.get $type) (i32.const 4)) (then (return (i32.const 0x81a4))))   ;; file 0644
    (i32.const 0x21b6))                                                                ;; console 0666

  ;; struct stat (144 bytes). The kernel gives apps no file times: all 0.
  (func $stat (param $e i32) (param $to i64) (result i64)
    (local $at i32)
    (if (local.get $e) (then (return (call $error (local.get $e)))))
    (local.set $at (i32.wrap_i64 (local.get $to)))
    (memory.fill (local.get $at) (i32.const 0) (i32.const 144))
    (i64.store offset=8 (local.get $at) (i64.load (i32.const 1096)))
    (i64.store offset=16 (local.get $at) (i64.const 1))
    (i32.store offset=24 (local.get $at) (call $mode))
    (i64.store offset=48 (local.get $at) (i64.load (i32.const 1120)))
    (i64.store offset=56 (local.get $at) (i64.const 4096))
    (i64.store offset=64 (local.get $at) (i64.shr_u (i64.add (i64.load (i32.const 1120)) (i64.const 511)) (i64.const 9)))
    (i64.const 0))

  ;; filestat of a path, or of $dir itself (AT_EMPTY_PATH), to 1088: 0 or -errno
  (func $find (param $dir i64) (param $p i64) (param $flags i64) (param $size i64) (result i64)
    (local $len i64)
    (local.set $len (call $path (i32.const 1152) (local.get $dir) (local.get $p) (local.get $size)))
    (if (i32.and (i64.eq (local.get $len) (i64.const -2))
                 (i64.ne (i64.and (local.get $flags) (i64.const 0x1000)) (i64.const 0)))
      (then (return (call $done (call $fd_filestat (i32.wrap_i64 (local.get $dir)) (i32.const 1088))))))
    (if (i64.lt_s (local.get $len) (i64.const 0)) (then (return (local.get $len))))
    (call $done (call $path_filestat (i32.const 3) (i32.const 0) (i32.const 1152) (i32.wrap_i64 (local.get $len)) (i32.const 1088))))

  (func (export "fstat") (param $fd i64) (param $to i64) (result i64)
    (call $stat (call $fd_filestat (i32.wrap_i64 (local.get $fd)) (i32.const 1088)) (local.get $to)))
  (func $newfstatat (export "newfstatat") (param $dir i64) (param $p i64) (param $to i64) (param $flags i64) (param $size i64) (result i64)
    (local $r i64)
    (local.set $r (call $find (local.get $dir) (local.get $p) (local.get $flags) (local.get $size)))
    (if (i64.ne (local.get $r) (i64.const 0)) (then (return (local.get $r))))
    (call $stat (i32.const 0) (local.get $to)))
  ;; there are no symbolic links to follow or not
  (func (export "lstat") (param $p i64) (param $to i64) (param $size i64) (result i64)
    (call $newfstatat (i64.const -100) (local.get $p) (local.get $to) (i64.const 0) (local.get $size)))
  ;; struct statx (256 bytes); the mask leaves out times, owner and inode
  (func (export "statx") (param $dir i64) (param $p i64) (param $flags i64) (param $mask i64) (param $to i64) (param $size i64) (result i64)
    (local $r i64) (local $at i32)
    (local.set $r (call $find (local.get $dir) (local.get $p) (local.get $flags) (local.get $size)))
    (if (i64.ne (local.get $r) (i64.const 0)) (then (return (local.get $r))))
    (local.set $at (i32.wrap_i64 (local.get $to)))
    (memory.fill (local.get $at) (i32.const 0) (i32.const 256))
    (i32.store (local.get $at) (i32.const 0x607))
    (i32.store offset=4 (local.get $at) (i32.const 4096))
    (i32.store offset=16 (local.get $at) (i32.const 1))
    (i32.store16 offset=28 (local.get $at) (call $mode))
    (i64.store offset=40 (local.get $at) (i64.load (i32.const 1120)))
    (i64.store offset=48 (local.get $at) (i64.shr_u (i64.add (i64.load (i32.const 1120)) (i64.const 511)) (i64.const 9)))
    (i64.const 0))

  (func (export "mkdir") (param $p i64) (param $mode i64) (param $size i64) (result i64)
    (local $len i64)
    (local.set $len (call $path (i32.const 1152) (i64.const -100) (local.get $p) (local.get $size)))
    (if (i64.lt_s (local.get $len) (i64.const 0)) (then (return (local.get $len))))
    (call $done (call $path_mkdir (i32.const 3) (i32.const 1152) (i32.wrap_i64 (local.get $len)))))
  (func $unlink (export "unlinkat") (param $dir i64) (param $p i64) (param $flags i64) (param $size i64) (result i64)
    (local $len i64)
    (local.set $len (call $path (i32.const 1152) (local.get $dir) (local.get $p) (local.get $size)))
    (if (i64.lt_s (local.get $len) (i64.const 0)) (then (return (local.get $len))))
    (if (i64.ne (i64.and (local.get $flags) (i64.const 0x200)) (i64.const 0))  ;; AT_REMOVEDIR
      (then (return (call $done (call $path_rmdir (i32.const 3) (i32.const 1152) (i32.wrap_i64 (local.get $len)))))))
    (call $done (call $path_unlink (i32.const 3) (i32.const 1152) (i32.wrap_i64 (local.get $len)))))
  (func (export "rmdir") (param $p i64) (param $size i64) (result i64)
    (call $unlink (i64.const -100) (local.get $p) (i64.const 0x200) (local.get $size)))
  ;; Unlike Linux, an existing target is refused (EEXIST): the kernel cannot
  ;; replace a file in one step, and removing it first could lose both.
  (func (export "renameat2") (param $dir i64) (param $p i64) (param $to_dir i64) (param $to i64) (param $flags i64)
                             (param $size i64) (param $to_size i64) (result i64)
    (local $len i64) (local $to_len i64)
    (if (i64.gt_u (local.get $flags) (i64.const 1)) (then (return (i64.const -22))))  ;; 1 = RENAME_NOREPLACE
    (local.set $len (call $path (i32.const 1152) (local.get $dir) (local.get $p) (local.get $size)))
    (if (i64.lt_s (local.get $len) (i64.const 0)) (then (return (local.get $len))))
    (local.set $to_len (call $path (i32.const 1408) (local.get $to_dir) (local.get $to) (local.get $to_size)))
    (if (i64.lt_s (local.get $to_len) (i64.const 0)) (then (return (local.get $to_len))))
    (call $done (call $path_rename (i32.const 3) (i32.const 1152) (i32.wrap_i64 (local.get $len))
                                   (i32.const 3) (i32.const 1408) (i32.wrap_i64 (local.get $to_len)))))

  ;; Read a whole folder at once: the kernel's position in a listing is an
  ;; index, which shifts when the program removes entries while it reads.
  (func $list (param $fd i32) (param $record i32) (result i64)
    (local $e i32) (local $slot i32) (local $at i32) (local $end i32) (local $count i32) (local $len i32) (local $entry i32)
    (local.set $e (call $fd_readdir (local.get $fd) (i32.const 10240) (i32.const 7168) (i64.const 0) (i32.const 1032)))
    (if (local.get $e) (then (return (call $error (local.get $e)))))
    (local.set $slot (i32.const 17408))
    (block $free
      (loop $next
        (br_if $free (i32.eqz (i32.load (local.get $slot))))
        (local.set $slot (i32.add (local.get $slot) (i32.const 4608)))
        (br_if $next (i32.lt_u (local.get $slot) (i32.const 63488))))
      (return (i64.const -24)))  ;; EMFILE
    (local.set $at (i32.const 10240))
    (local.set $end (i32.add (local.get $at) (i32.load (i32.const 1032))))
    (local.set $entry (i32.add (local.get $slot) (i32.const 8)))
    (block $over
      (loop $next
        (br_if $over (i32.gt_u (i32.add (local.get $at) (i32.const 24)) (local.get $end)))
        (local.set $len (i32.load offset=16 (local.get $at)))
        (if (i32.gt_u (local.get $len) (i32.const 32)) (then (return (i64.const -5))))
        ;; 128 is all the kernel lists: there may be more, so say so (EOVERFLOW)
        (if (i32.eq (local.get $count) (i32.const 127)) (then (return (i64.const -75))))
        (i32.store8 (local.get $entry) (i32.load8_u offset=20 (local.get $at)))
        (i32.store8 offset=1 (local.get $entry) (local.get $len))
        (memory.copy (i32.add (local.get $entry) (i32.const 2)) (i32.add (local.get $at) (i32.const 24)) (local.get $len))
        (local.set $entry (i32.add (local.get $entry) (i32.const 34)))
        (local.set $count (i32.add (local.get $count) (i32.const 1)))
        (local.set $at (i32.add (local.get $at) (i32.add (local.get $len) (i32.const 24))))
        (br $next)))
    (i32.store (local.get $slot) (i32.const 1))
    (i32.store offset=4 (local.get $slot) (local.get $count))
    (i32.store offset=4 (local.get $record) (local.get $slot))
    (i64.const 0))

  ;; struct linux_dirent64: inode u64, position i64, size u16, type u8, name
  (func (export "getdents64") (param $fd i64) (param $to i64) (param $size i64) (result i64)
    (local $record i32) (local $slot i32) (local $i i32) (local $entry i32) (local $len i32) (local $n i32)
    (local $at i32) (local $r i64)
    (local.set $record (call $record (i32.wrap_i64 (local.get $fd))))
    (if (i32.eqz (local.get $record)) (then (return (i64.const -9))))
    (if (i32.eqz (i32.load offset=4 (local.get $record)))
      (then
        (local.set $r (call $list (i32.wrap_i64 (local.get $fd)) (local.get $record)))
        (if (i64.ne (local.get $r) (i64.const 0)) (then (return (local.get $r))))))
    (local.set $slot (i32.load offset=4 (local.get $record)))
    (local.set $at (i32.wrap_i64 (local.get $to)))
    (block $over
      (loop $next
        (local.set $i (i32.load offset=8 (local.get $record)))
        (br_if $over (i32.ge_u (local.get $i) (i32.load offset=4 (local.get $slot))))
        (local.set $entry (i32.add (i32.add (local.get $slot) (i32.const 8)) (i32.mul (local.get $i) (i32.const 34))))
        (local.set $len (i32.load8_u offset=1 (local.get $entry)))
        (local.set $n (i32.and (i32.add (local.get $len) (i32.const 27)) (i32.const -8)))
        (if (i64.gt_u (i64.add (local.get $r) (i64.extend_i32_u (local.get $n))) (local.get $size))
          (then
            (br_if $over (i64.ne (local.get $r) (i64.const 0)))
            (return (i64.const -22))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (memory.fill (local.get $at) (i32.const 0) (local.get $n))
        (i64.store (local.get $at) (i64.extend_i32_u (local.get $i)))
        (i64.store offset=8 (local.get $at) (i64.extend_i32_u (local.get $i)))
        (i32.store16 offset=16 (local.get $at) (local.get $n))
        (i32.store8 offset=18 (local.get $at)
          (select (i32.const 4) (i32.const 8) (i32.eq (i32.load8_u (local.get $entry)) (i32.const 3))))
        (memory.copy (i32.add (local.get $at) (i32.const 19)) (i32.add (local.get $entry) (i32.const 2)) (local.get $len))
        (i32.store offset=8 (local.get $record) (local.get $i))
        (local.set $at (i32.add (local.get $at) (local.get $n)))
        (local.set $r (i64.add (local.get $r) (i64.extend_i32_u (local.get $n))))
        (br $next)))
    (local.get $r))

  (func $exit (export "exit_group") (param $status i64) (result i64)
    (call $proc_exit (i32.and (i32.wrap_i64 (local.get $status)) (i32.const 255)))
    (unreachable))
  (func (export "exit") (param $status i64) (result i64) (call $exit (local.get $status))))
