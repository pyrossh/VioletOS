ENTRY(_start)
SECTIONS {
    . = 0;
    .text : { KEEP(*(.text.head)) *(.text*) }
    .rodata : ALIGN(16) { *(.rodata*) }
    .data : ALIGN(4096) {
        _data_start = .;
        *(.data*) *(.got*)
    }
    .rela.dyn : ALIGN(8) { _rela_start = .; *(.rela*) _rela_end = .; }
    /* Zeros in the file too, since the payload follows: the image needs no memory past its end. */
    .bss (NOLOAD) : ALIGN(4096) {
        _bss_start = .;
        *(.bss*) *(COMMON)
        . = ALIGN(16);
        . += 0x10000;
        _stack_top = .;
        . = ALIGN(4096);
        _bss_end = .;
    }
    .payload : ALIGN(4096) { KEEP(*(.payload)) }
    /* The apps in two parts, clear of the piece in between that Pixel bootloaders were seen to
       overwrite in a large image (0x17f0000 to 0x1840000). build.py has the same numbers. */
    .first 0x400000 : { KEEP(*(.first)) }
    .second 0x1850000 : { KEEP(*(.second)) }
    _image_end = .;
    /DISCARD/ : { *(.comment) *(.note*) *(.eh_frame*) *(.dynsym) *(.dynstr) *(.hash) *(.gnu.hash) *(.dynamic) *(.interp) }
}
