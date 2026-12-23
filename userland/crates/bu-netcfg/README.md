# Network configuration

The commands use proc_pid_net(5), netdevice(7), arp(7), ioctl_list(2),
netlink(7), and rtnetlink(7). Linux route changes use a new route socket
for each request. ip and ss ask through the kernel module, which builds
netlink requests and reads their answers. Breenix uses the K16 route ioctl.
The private DHCP operations are specific to K33. All programs run with caller
credentials.

BU_NETCFG_ROOT selects offline replay. Its presence disables live control,
even on missing files and malformed replies. Files are limited to 1 MiB each,
with at most 4096 rows per network table. Paths below are relative to the root.

- proc/net contains ordinary text snapshots.
- ioctl holds decoded replies in columns for device, index, hexadecimal
  flags, hardware type, MTU, MAC, hexadecimal IPv4 address and mask in
  network order (both dashes when absent), and queue length.
- requests holds ordered little-endian request numbers and sizes (32 bits
  each), the request bytes, and a 32-bit errno. Zero means success.
- netlink holds request and acknowledgement pairs in wire order.
  Without this file, route operations use ioctl replay.
- kernel holds what ip and ss asked over netlink. A line `> PROTOCOL HEX` is a
  request, and each line `< HEX` after it is a message of the answer. A line
  `= ID PATH` names a control group. bcapture writes this file
  with the examples `ip-record` and `ss-record`, from what the capture
  container's kernel answers.
  A question may repeat, and a change must come in its recorded turn. Without
  this file, ip and ss read the tables and ioctl replies, as they do on Breenix.

A mismatch fails immediately. A successful command must also have consumed
every recorded operation. Replay never runs interface hooks.
