# lsof(8)

The daily and full sets are `-p -u -n -P +D -t -i`. The fixture exercises
descriptor access, mappings, recursive lookup and process selection.
Addresses and ports have no name lookups to suppress with `-nP` while
socket links report only inodes. The local refusal for `-i` is pending
the TCP and UDP tables with inodes and is excluded from coverage.
