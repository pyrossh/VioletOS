ENTRY(_start)
SECTIONS
{
    /* It runs wherever the bootloader puts it: head.S adds that place to every
       address that is kept in the image (.rela.dyn). */
    . = 0;
    .text : { KEEP(*(.text.head)) *(.text .text.*) }
    .rodata : { *(.rodata .rodata.*) }
    .rela.dyn : ALIGN(8) { _rela_start = .; *(.rela .rela.*) _rela_end = .; }
    .data : ALIGN(4096) { *(.data .data.*) *(.got .got.*) }
    . = ALIGN(4096);
    _bss_start = .;
    .bss (NOLOAD) : { *(.bss .bss.*) *(COMMON) }
    . = ALIGN(4096);
    _bss_end = .;
    _image_end = .;
    /DISCARD/ : { *(.comment) *(.note*) *(.eh_frame*) }
}
