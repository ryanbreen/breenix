# SMB mounts

As root, create a root-owned mode 0600 credentials file containing `username=`,
`password=` and, optionally, `domain=` on separate lines. Mount a share with:

```text
mount -t smb //HOST/SHARE /mnt/share -o credfile=/etc/share.cred[,port=N][,vers=3.0.2]
```

The directory must already exist. The default port is 445 and the default
negotiation allows SMB 3.1.1. The daemon authenticates and connects the tree
before mounting; the printed READY line reports the negotiated dialect and
whether the connection requires encryption. Unmounting closes the serving
endpoint and the daemon exits. Credentials are read from the file, not passed
on the command line.

The server checks access as the share's one account, and the kernel checks it
against the owner and mode the daemon reports. Directories report mode 0755 and
files 0644, owned by root unless `uid=N` and `gid=N` name a local owner. To let
an ordinary user create, replace, and delete files on the share, mount it with
that user's numbers:

```text
mount -t smb //HOST/SHARE /mnt/share -o credfile=/etc/share.cred,uid=1000,gid=1000
```

Other local users can then read the share but not write to it.


At boot, the service `shares` mounts what needs the network, once that is up (init has mounted the local disks of
`/etc/fstab` before). `mount -a` mounts all of them. Put one share per line in `/etc/shares`, with four whitespace-separated fields:

```text
//HOST/SHARE /mnt/share smb credfile=/etc/share.cred,port=445
```

Blank lines and lines beginning with `#` are ignored. The mount directory must
already exist. Entries already present in `/proc/mounts` are skipped. Invalid
lines and failed mounts are reported on standard error; other entries are still
attempted and the command exits with status 1 if any failed. A missing
`/etc/shares` is silently accepted. Running `mount` without arguments lists
current mounts.

Two paths to one directory are one entry: a trailing slash, repeated slashes, and
symbolic links do not matter.

Directories can be as deep as the server takes them. The protocol sends whole
paths, so a server that has a limit for them refuses what is longer, also where
a program goes down with openat(2), which a disk of our own has no limit for.

A share on which the account may change nothing is mounted read-only: `mount`
lists it as `ro`, and a change fails with EROFS. The server says so when the
daemon connects (MS-SMB2 2.2.10, MaximalAccess). An account that may only add
directories, or only delete, can do that: such a share is `rw`, as is one that
only the permissions of its files protect, and the server refuses the rest.

`mount` prints why the daemon could not mount a share, and succeeds only when
the daemon has all that it needs to serve it. Once the share is mounted, the
daemon's messages go to the kernel's log (`dmesg`), such as the count of its
connections that were lost and made again.

A new file is written through the handle with which the server created it. When
another machine renames that file and puts its own at the name, the open file
stays the first one, and the name gets another inode number, in a listing too.
If the connection is lost while the server creates the file, and the name is taken
once it is back, the open fails with EIO: the daemon cannot know whose file that is,
and O_TRUNC would empty it. An empty file of our own can stay at the name.
A truncation by name that is interrupted fails with EIO too, if the server gives
its files no numbers and the file at the name does not have the new size.

## QEMU suite fixture

`gui-apps` selections that use Gus Kit SMB and the `network-shares` suite
use the dedicated `breenix-qemu-smb` instance on the boot host. Provision it
with `python3 scripts/qemu-smb-install.py`. The installer uses the SSH alias
and SMB credentials already in the private VM site file (default
`~/.config/breenix/vm-site`). It is safe to run again when the fixture is idle.

The QEMU launcher forwards its local port over SSH to the boot host's
`127.0.0.1:1445` proxy for that instance. The guest continues to mount
through `10.0.2.2` and the forwarded port. The admission helper holds
`/var/lib/breenix-qemu-smb/lease.lock` inside the instance through guest
shutdown and SMB recovery. Another QEMU admission fails while the lock is
held.

To check admission and exercise the stop/start used by `gui-apps` without a
guest, run `python3 scripts/qemu-smb-restart.py reset`.
