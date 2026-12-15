.section .text._start
.global _start
.type _start, %function
_start:
    bl main
    mov x8, #0
    svc #0
1:
    b 1b
.size _start, .-_start
