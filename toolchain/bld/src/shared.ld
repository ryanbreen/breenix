/* A shared object that a hosted program loads (a procedural macro in rustc).
 * The loads are those of linker-hosted.ld, at addresses from 0. What the
 * loader writes once comes first in the last load, and is read-only after. */
ENTRY(_start)

PHDRS {
    text PT_LOAD FILEHDR PHDRS FLAGS(5);
    rodata PT_LOAD FLAGS(4);
    data PT_LOAD FLAGS(6);
    tls PT_TLS FLAGS(4);
    eh_frame PT_GNU_EH_FRAME FLAGS(4);
    stack PT_GNU_STACK FLAGS(6);
}

SECTIONS {
    . = 0 + SIZEOF_HEADERS;

    .text : ALIGN(4K) {
        HIDDEN(__breenix_text_start = .);
        *(.text .text.* .plt)
    } :text

    . = ALIGN(4K);
    .hash : { *(.hash) } :rodata
    .dynsym : { *(.dynsym) } :rodata
    .dynstr : { *(.dynstr) } :rodata
    .rela.dyn : { *(.rela.dyn) } :rodata
    .rodata : { *(.rodata .rodata.*) } :rodata
    .eh_frame_hdr : { *(.eh_frame_hdr) } :rodata :eh_frame
    .eh_frame : { *(.eh_frame .eh_frame.*) } :rodata
    .gcc_except_table : { *(.gcc_except_table .gcc_except_table.*) } :rodata

    . = ALIGN(4K);
    .dynamic : { *(.dynamic) } :data
    .data.rel.ro : { *(.data.rel.ro .data.rel.ro.* .data.DW.ref.*) } :data
    .init_array : {
        KEEP(*(SORT_BY_INIT_PRIORITY(.init_array.*)))
        KEEP(*(.init_array))
    } :data
    .fini_array : {
        KEEP(*(SORT_BY_INIT_PRIORITY(.fini_array.*)))
        KEEP(*(.fini_array))
    } :data
    .got : { *(.got .got.*) } :data
    HIDDEN(__breenix_got_start = SIZEOF(.got) ? ADDR(.got) : 0);

    . = ALIGN(4K);
    .data : ALIGN(4K) { *(.data .data.*) } :data
    .tdata : ALIGN(MAX(ALIGNOF(.tdata), ALIGNOF(.tbss))) { *(.tdata .tdata.*) } :data :tls
    .tbss : { *(.tbss .tbss.*) } :data :tls
    .bss : ALIGN(4K) { *(.bss .bss.*) } :data
}
