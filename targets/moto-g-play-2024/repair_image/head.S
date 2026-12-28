// The repair images as the bootloader starts them: an arm64 Image, whose stack is in it. Any
// exception, at the level it runs at, goes to image_fault (mod.rs).
    .section .text.head, "ax"
    .globl _start
_start:
    b       entry
    .long   0
    .quad   0                       // text_offset
    .quad   _image_end - _start     // image_size, includes .bss and stack
    .quad   0xa                     // LE, 4K pages, place anywhere
    .quad   0, 0, 0
    .ascii  "ARM\x64"
    .long   0

entry:
    msr     daifset, #0xf
    mov     x19, x0                 // FDT
    adr     x1, vectors
    mrs     x2, CurrentEL
    cmp     x2, #(2 << 2)
    b.ne    1f
    msr     vbar_el2, x1
    b       2f
1:  msr     vbar_el1, x1
    mrs     x3, cpacr_el1
    orr     x3, x3, #(3 << 20)
    msr     cpacr_el1, x3
2:  isb
    adrp    x1, _bss_start
    add     x1, x1, :lo12:_bss_start
    adrp    x2, _bss_end
    add     x2, x2, :lo12:_bss_end
0:  cmp     x1, x2
    b.hs    0f
    str     xzr, [x1], #8
    b       0b
0:
    adrp    x1, _stack_top
    add     x1, x1, :lo12:_stack_top
    mov     sp, x1
    adrp    x0, _start              // linked for address 0 (link.ld)
    add     x0, x0, :lo12:_start
    adrp    x1, _rela_start
    add     x1, x1, :lo12:_rela_start
    adrp    x2, _rela_end
    add     x2, x2, :lo12:_rela_end
5:  cmp     x1, x2
    b.hs    6f
    ldp     x3, x4, [x1], #16       // where; what kind: with -pie, always this one
    ldr     x5, [x1], #8
    add     x5, x5, x0
    str     x5, [x3, x0]
    b       5b
6:
    mov     x0, x19
    adrp    x1, _start
    add     x1, x1, :lo12:_start
    adrp    x2, _image_end
    add     x2, x2, :lo12:_image_end
    bl      image_main
3:  wfe
    b       3b

fault:
    adrp    x2, _stack_top
    add     x2, x2, :lo12:_stack_top
    mov     sp, x2
    bl      image_fault
4:  wfe
    b       4b

    .balign 2048
vectors:
    .rept   16
    b       fault
    .balign 128
    .endr

    .section .bss, "aw", %nobits
    .balign 16
    .space  65536
_stack_top:
