/* Userspace program linker script for Rust std programs
 *
 * This linker script is required to place userspace programs at 0x40000000
 * to avoid conflicts with kernel page table mappings at lower addresses.
 */
ENTRY(_start)

PHDRS {
    text PT_LOAD FILEHDR PHDRS FLAGS(5);
    rodata PT_LOAD FLAGS(4);
    data PT_LOAD FLAGS(6);
    tls PT_TLS FLAGS(4);
    stack PT_GNU_STACK FLAGS(6);
}

SECTIONS {
    . = 0x40000000 + SIZEOF_HEADERS; /* Start at 1GB (userspace area) */

    .text : ALIGN(4K) {
        *(.text .text.*)
    } :text

    /* Each load starts on a page of its own, also when its first section is
     * empty: a linker drops that section, and its alignment with it. */
    . = ALIGN(4K);
    .rodata : ALIGN(4K) {
        *(.rodata .rodata.*)
    } :rodata

    /* Static references have relocations resolved by this fixed-address link.
     * Their descriptors must remain read-only, like the tables they name. They
     * have an output section of their own, because their input sections are
     * writable and would mark .rodata so. */
    .data.rel.ro : {
        *(.data.rel.ro .data.rel.ro.*)
    } :rodata

    . = ALIGN(4K);
    .data : ALIGN(4K) {
        *(.data .data.*)
    } :data

    /* The global offset table. A linker puts a section that no rule names
     * after one like it, which was the TLS template or .bss: the first made
     * the table a part of PT_TLS, and the second put .bss into the file. */
    .got : {
        *(.got .got.*)
    } :data

    /* Thread-local storage template, ahead of .bss so .bss stays out of the
     * file. The C library reads it through PT_TLS, and gives the copy of a
     * thread the alignment of the segment, so the template starts at it too:
     * the offsets that the linker writes into the code count on that. */
    .tdata : ALIGN(MAX(ALIGNOF(.tdata), ALIGNOF(.tbss))) {
        *(.tdata .tdata.*)
    } :data :tls

    .tbss : {
        *(.tbss .tbss.*)
    } :data :tls

    .bss : ALIGN(4K) {
        *(.bss .bss.*)
    } :data
}
