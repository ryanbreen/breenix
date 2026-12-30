# The firewall, beside Linux's

These scripts drive Debian's own `nft` (nftables 1.1.3) and compare what it prints,
its errors, its exit statuses, which packets arrive, and what the counters say.
Every one of them throws away the rules of the machine it runs on, so run them in a
network namespace on Linux and on a guest of your own on Breenix, never on a machine
that is in use.

| Script | What it checks | Must be |
| --- | --- | --- |
| `rules.sh` | About 500 commands: tables, chains, rules, handles, sets, maps, timeouts, translations, whole files, and what `nft monitor` hears | The same on both |
| `packets.py` | About 400 lines on packets: the states of connections, chains and jumps, 56 kinds of match, what programs see of `drop` and `reject`, limits, fragments, and timeouts | The same on both |
| `forward.py` | A machine between two networks, about 540 lines on packets of the hosts on both: forwarding and its errors, each kind of address, redirects, each hook, the order of chains, translations, and what an address that goes ends | The same on both, but for the differences below |
| `refused.sh` | What `nft` can say and Breenix does not do. None of it may be taken | `refused.txt` on Breenix |
| `wire.py` | What Linux says of packets that another host forges: errors, answers, and sources | For Debian alone. `tools/firewall-host-tests/src/connections.rs` and `tools/udp-host-tests/src/option_checks.rs` have the cases, and name what is stricter on Breenix |

On Debian, in a privileged container with `nftables`, `python3`, and `iproute2`:

```sh
unshare --net sh -c 'ip link set lo up; sh rules.sh' >rules.linux
unshare --net sh -c 'ip link set lo up; python3 packets.py' >packets.linux
unshare --net sh -c 'ip link set lo up; python3 wire.py'
```

On Breenix, in a root of the same Debian with `/proc`, `/dev`, and `/sys`. The rules
of `rules.sh` refuse SSH on the way, so it runs on its own:

```sh
chroot /debian sh -c '(sh /suite/rules.sh; nft flush ruleset) >/tmp/rules.breenix 2>&1 </dev/null &'
chroot /debian python3 /suite/packets.py >packets.breenix
chroot /debian sh /suite/refused.sh | diff refused.txt -
```

`forward.py` is all the other hosts on the machine's cable. On Debian it makes that
cable itself. On Breenix it runs beside QEMU, and the cable is a socket: start the guest
with `BREENIX_QEMU_PRE_EXEC_GATE` naming `cable.py`, which puts the guest's card, the
login by SSH, and a socket at port 22909 of 127.0.0.1 on one cable. The second argument is a command that runs a line of the shell as root in
the Debian of the guest:

```sh
unshare --net sh -c 'ip link set lo up; python3 forward.py' >forward.linux
python3 forward.py --qemu 22909 'ssh guest chroot /debian /bin/sh -c' >forward.breenix
```

It differs in these lines, on purpose. docs/networking.md says why:

- `from` and `to` an address that is of one host or one link, or of nobody, and an address of
  the machine itself: nothing on Breenix, and on Linux the packet or an error
- a routing header of type 2, 3, or 4 to the machine itself: Breenix does with it as with one
  that it does not know (RFC 8200, section 4.4), and Linux says nothing
- `record the route` has 10.2.0.1, and Linux 10.1.0.1
- an error for a neighbor that does not answer, or for a rejected packet, quotes a time to
  live of 64, and Linux 63
- a redirect for a packet that no rule lets through, or that is translated, and one of
  IPv6's at once after another: on Linux alone
- `a sum that is wrong stays wrong` has the outside address, and on Linux the inside one
- IPv6 fragments that were put together for the rules leave with up to 1,280 bytes, and
  on Linux as they came
- which of its own IPv6 addresses the machine sends from, when each would do

A user who is root only in a user namespace of their own gets nothing of the
rules. A chroot cannot make such a namespace, so make it first:
`unshare --user --map-root-user chroot /debian /usr/sbin/nft list ruleset` must say
that the operation is not permitted.
