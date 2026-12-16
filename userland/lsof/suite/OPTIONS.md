# lsof(8)

The daily and full sets are `-p -u -n -P +D -t -i`.
The [lsof(8)](https://man7.org/linux/man-pages/man8/lsof.8.html) Internet
selector matches either endpoint in the K23 IPv4 TCP and UDP tables.
It accepts `[4][TCP|UDP][@HOST][:PORT,...]`, including numeric ranges.
`-n` and `-P` suppress display names from hosts(5) and services(5).

Only readable descriptor links identify a process. Ordinary listings
also resolve Unix socket names. K23 exports a slot number for Unix
sockets, so the unavailable kernel address in DEVICE is shown as a dash.
The Linux captures cover empty selections. Host fixtures exercise socket
rows, byte names, partial matches and process exclusions.
