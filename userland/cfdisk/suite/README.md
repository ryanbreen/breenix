The reference rows use the pinned Linux cfdisk binary. The three image
cases drive the Wonderland editor with keystrokes on stdin. They check
file bytes independently of the terminal renderer.

The four-sector image has a DOS label, a two-sector Linux partition at
sector one, and a sentinel at the beginning of its data. The decline and
prohibit cases must leave every byte unchanged. In change, the expected
image differs only at offsets 446 and 450. The boot byte becomes 0x80,
and the partition type becomes 0x82 (UEFI 2.10, section 5.2).
