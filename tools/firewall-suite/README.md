# The firewall, beside Linux's

These scripts drive Debian's own `nft` (nftables 1.1.3) and compare what it prints,
its errors, its exit statuses, which packets arrive, and what the counters say.
Every one of them throws away the rules of the machine it runs on, so run them in a
network namespace on Linux and on a guest of your own on Breenix, never on a machine
that is in use.

| Script | What it checks | Must be |
| --- | --- | --- |
| `rules.sh` | About 250 commands: tables, chains, rules, handles, sets, maps, whole files, and what `nft monitor` hears | The same on both |
| `packets.py` | About 400 lines on packets: the states of connections, chains and jumps, 56 kinds of match, what programs see of `drop` and `reject`, limits, fragments, and timeouts | The same on both |
| `refused.sh` | What `nft` can say and Breenix does not do. None of it may be taken | `refused.txt` on Breenix |

On Debian, in a privileged container with `nftables`, `python3`, and `iproute2`:

```sh
unshare --net sh -c 'ip link set lo up; sh rules.sh' >rules.linux
unshare --net sh -c 'ip link set lo up; python3 packets.py' >packets.linux
```

On Breenix, in a root of the same Debian with `/proc`, `/dev`, and `/sys`. The rules
of `rules.sh` refuse SSH on the way, so it runs on its own:

```sh
chroot /debian sh -c '(sh /suite/rules.sh; nft flush ruleset) >/tmp/rules.breenix 2>&1 </dev/null &'
chroot /debian python3 /suite/packets.py >packets.breenix
chroot /debian sh /suite/refused.sh | diff refused.txt -
```

A user who is root only in a user namespace of their own gets nothing of the
rules. A chroot cannot make such a namespace, so make it first:
`unshare --user --map-root-user chroot /debian /usr/sbin/nft list ruleset` must say
that the operation is not permitted.
