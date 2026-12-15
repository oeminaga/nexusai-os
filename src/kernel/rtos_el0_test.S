// QEMU-only EL0 RTOS fixture. These routines are copied into user pages;
// they use only PC-relative data and SVC, never kernel addresses.

.global rtos_el0_test_enter
rtos_el0_test_enter:
    mov x3, x0
    ldr x0, [x3, #248]
    ldp x1, x2, [x3, #256]
    msr sp_el0, x0
    msr elr_el1, x1
    msr spsr_el1, x2
    add x4, x3, #272
    ldp q0,  q1,  [x4, #0]
    ldp q2,  q3,  [x4, #32]
    ldp q4,  q5,  [x4, #64]
    ldp q6,  q7,  [x4, #96]
    ldp q8,  q9,  [x4, #128]
    ldp q10, q11, [x4, #160]
    ldp q12, q13, [x4, #192]
    ldp q14, q15, [x4, #224]
    ldp q16, q17, [x4, #256]
    ldp q18, q19, [x4, #288]
    ldp q20, q21, [x4, #320]
    ldp q22, q23, [x4, #352]
    ldp q24, q25, [x4, #384]
    ldp q26, q27, [x4, #416]
    ldp q28, q29, [x4, #448]
    ldp q30, q31, [x4, #480]
    add x4, x3, #784
    ldp x0, x1, [x4]
    msr fpcr, x0
    msr fpsr, x1
    ldp x0,  x1,  [x3, #0]
    ldp x4,  x5,  [x3, #32]
    ldp x6,  x7,  [x3, #48]
    ldp x8,  x9,  [x3, #64]
    ldp x10, x11, [x3, #80]
    ldp x12, x13, [x3, #96]
    ldp x14, x15, [x3, #112]
    ldp x16, x17, [x3, #128]
    ldp x18, x19, [x3, #144]
    ldp x20, x21, [x3, #160]
    ldp x22, x23, [x3, #176]
    ldp x24, x25, [x3, #192]
    ldp x26, x27, [x3, #208]
    ldp x28, x29, [x3, #224]
    ldr x30, [x3, #240]
    ldp x2, x3, [x3, #16]
    eret

.global rtos_el0_worker_a_start
rtos_el0_worker_a_start:
    // x19 carries worker B's PID from the fixture launcher.
    mov x0, #1
    mov x8, #401
    svc #0
    mov x20, x0
    mov x0, x19
    mov x1, #1
    mov x2, x20
    mov x8, #404
    svc #0
    mov x21, #0x10
    mov x22, #4
.La_send:
    mov x0, x20
    mov x1, x21
    mov x2, #-1
    mov x8, #402
    svc #0
    cbnz x0, .La_fail
    add x21, x21, #1
    subs x22, x22, #1
    b.ne .La_send
    movi v5.16b, #0x5a
    movz x23, #0x5a5a
    movk x23, #0x5a5a, lsl #16
    movz x24, #0x4240
    movk x24, #0x000f, lsl #16
.La_busy:
    subs x24, x24, #1
    b.ne .La_busy
    umov w0, v5.s[0]
    cmp w0, w23
    b.ne .La_fail
    adr x1, .La_pass_msg
    mov x0, #1
    mov x2, #17
    mov x8, #1
    svc #0
.La_wait:
    wfi
    b .La_wait
.La_fail:
    adr x1, .La_fail_msg
    mov x0, #1
    mov x2, #17
    mov x8, #1
    svc #0
    b .La_wait
.La_pass_msg:
    .ascii "rtos-el0: A PASS\n"
.La_fail_msg:
    .ascii "rtos-el0: A FAIL\n"
.global rtos_el0_worker_a_end
rtos_el0_worker_a_end:

.global rtos_el0_worker_b_start
rtos_el0_worker_b_start:
    movi v5.16b, #0xa5
    mov x0, #1
    mov x1, #-1
    mov x8, #405
    svc #0
    mov x20, x0
    cmp x20, #8
    b.hs .Lb_notify_fail
    mov x21, #0x10
    mov x22, #4
.Lb_receive:
    mov x0, x20
    mov x1, #-1
    mov x8, #403
    svc #0
    cmp x0, x21
    b.ne .Lb_receive_fail
    add x21, x21, #1
    subs x22, x22, #1
    b.ne .Lb_receive
    movz x23, #0xa5a5
    movk x23, #0xa5a5, lsl #16
    movz x24, #0x4240
    movk x24, #0x000f, lsl #16
.Lb_busy:
    subs x24, x24, #1
    b.ne .Lb_busy
    umov w0, v5.s[0]
    cmp w0, w23
    b.ne .Lb_simd_fail
    adr x1, .Lb_pass_msg
    mov x0, #1
    mov x2, #17
    mov x8, #1
    svc #0
.Lb_wait:
    wfi
    b .Lb_wait
.Lb_notify_fail:
    adr x1, .Lb_notify_fail_msg
    b .Lb_report_fail
.Lb_receive_fail:
    sub sp, sp, #16
    str x0, [sp]
    mov x1, sp
    mov x0, #1
    mov x2, #8
    mov x8, #1
    svc #0
    add sp, sp, #16
    adr x1, .Lb_receive_fail_msg
    b .Lb_report_fail
.Lb_simd_fail:
    adr x1, .Lb_simd_fail_msg
.Lb_report_fail:
    mov x0, #1
    mov x2, #18
    mov x8, #1
    svc #0
    b .Lb_wait
.Lb_pass_msg:
    .ascii "rtos-el0: B PASS\n"
.Lb_notify_fail_msg:
    .ascii "rtos-el0: B NFAIL\n"
.Lb_receive_fail_msg:
    .ascii "rtos-el0: B RFAIL\n"
.Lb_simd_fail_msg:
    .ascii "rtos-el0: B SFAIL\n"
.global rtos_el0_worker_b_end
rtos_el0_worker_b_end:

.global rtos_el0_idle_start
rtos_el0_idle_start:
    wfi
    b rtos_el0_idle_start
.global rtos_el0_idle_end
rtos_el0_idle_end:
