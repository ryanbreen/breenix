The reference is util-linux-extra 2.41.5's exch in the pinned Debian image.
The swap cases record the tree after the exchange, so a copy in place of an
exchange would show. FreeBSD has no exchange call, and exch reports the
refusal there. The kernel side on Breenix is renameat2(2) with
RENAME_EXCHANGE (need K46).
