# pmap(1)

Daily options are `-x` and `-XX`. Full coverage adds `-X -d -q -A -p -k`.
The host tests use proc_pid_maps(5) and proc_pid_smaps(5) records with
known ranges and dirty-page counts. The guest selects address zero so
the expected totals are independent of the worker's load address.
The missing PID cases use the Linux reference.
