The fixture is a constructed AArch64 ELF64 object. Its eight text bytes
carry no instructions to execute. A DWARF 5 line program maps the first
four bytes to line 7 and the rest to line 10 of /src/trace.cc. The
function has an inline call at line 30. The end address is exclusive.

The ELF layout follows the System V gABI. DWARF 5 sections 3.3, 6.2,
and 7 define the debug records. See the man7.org addr2line(1) page
for the interface. The pinned Linux bcapture oracle supplies the outputs.
