# Breenix on Google Compute Engine

Breenix can run directly on a small virtual machine of Google Compute Engine, with no other operating system below
it. This page says what that machine is, according to Google's public documentation, and which kind of machine the
image is made for. The documentation was read on December 26, 2026. No source code of Google's guest software, and no
driver of another system, was read.

## The machine types

| Type | Disk | Network card | Smallest machine | Fits |
|---|---|---|---|---|
| E2 (x86-64) | virtio-scsi | virtio-net or gVNIC | `e2-micro`: 2 shared processors, 1 GB | yes |
| T2A (ARM64) | NVMe only | gVNIC only | `t2a-standard-1`: 1 processor, 4 GB | no |
| N4A, C4A, N4, and others of the third generation and later (both) | NVMe only | gVNIC only | `n4a-highcpu-1`: 1 processor, 2 GB | no |

Sources: [general-purpose machines](https://docs.cloud.google.com/compute/docs/general-purpose-machines) and
[building a custom operating system](https://docs.cloud.google.com/compute/docs/images/building-custom-os), which
says that virtio-net is only on the first and second generation of machines, and that T2A and the third generation
need gVNIC and NVMe.

**The target is x86-64 on E2, and first of all `e2-micro`.** It is the cheapest machine, it is in each region, it is
the one type in the free tier, and its disk and network card are described by the public virtio and SCSI standards.
The ARM64 machines need gVNIC, for which there is no such standard, and the smallest costs about four times as much
([prices](https://cloud.google.com/products/compute/pricing/general-purpose)). An E2
machine may have an Intel or an AMD processor, chosen when it is created, so the kernel must run on both.

## The devices of an E2 machine

From [building a custom operating system](https://docs.cloud.google.com/compute/docs/images/building-custom-os),
unless another page is named:

| Part | What it is | What Breenix does |
|---|---|---|
| Buses | Conventional PCI: an Intel 82371AB/EB/MB PIIX4 ACPI bridge and a PIIX4 ISA bridge. There is no word of PCI Express. | Configuration space by I/O ports; no need for an MCFG table |
| Disk | Virtio-SCSI, PCI ID `1af4:1004`, subsystem ID 8. SPC-4 and SBC-3 commands, one request queue, sectors of 512 bytes on 4 KiB blocks, disks only | `drivers/virtio/scsi.rs`, on the same engine as virtio-blk |
| Network card | Virtio-net, PCI ID `1af4:1000`, subsystem ID 1. Checksum offload and segmentation offload can be used | `drivers/virtio/net_legacy.rs`, with both for what it sends, where the device offers them (the boot log names the features in use) |
| Interrupts | "PCI_MSI" is on the list for high-performance interrupts; which pin a card uses is in ACPI only | MSI-X |
| Clock | KVM's paravirtual clock is on the list. A move to another host can make the clock [jump by up to 5 seconds](https://docs.cloud.google.com/compute/docs/instances/live-migration-process) | The TSC, measured against the ACPI timer, and SNTP |
| Serial ports | Four 16550A. [Port 1](https://docs.cloud.google.com/compute/docs/troubleshooting/troubleshooting-using-serial-console) at I/O address 0x3f8, IRQ 4, is the console; any speed works | The kernel log and the login |
| Screen, keyboard | None, unless a display device is added | The boot does without a frame buffer |
| Firmware | BIOS, or [UEFI](https://docs.cloud.google.com/compute/docs/images/create-custom) when the image has the guest feature `UEFI_COMPATIBLE`. Secure Boot is off by default | UEFI, without Secure Boot |

The page calls both cards by their transitional PCI IDs, and does not say whether they have only the legacy interface
or the modern one also. The drivers work with either.

## The image

From [importing an image](https://docs.cloud.google.com/compute/docs/import/import-existing-image):

- a raw disk, whose file must be named `disk.raw`, with a size that is a whole number of GB, at most 2048 GB;
- in a tar file of the old GNU format, compressed with gzip (`tar --format=oldgnu -Sczf NAME.tar.gz disk.raw`);
- the tar file goes to a bucket of Cloud Storage, and the image is made from it with the guest feature
  `UEFI_COMPATIBLE`.

[Guest features](https://docs.cloud.google.com/compute/docs/images/create-custom) tell Google what the system can do.
Breenix needs only `UEFI_COMPATIBLE`. `VIRTIO_SCSI_MULTIQUEUE`, `GVNIC`, `MULTI_IP_SUBNET`, and
`SEV_CAPABLE` stay off.

## The network

| Topic | What the network does | Source |
|---|---|---|
| IPv4 address | DHCP, with a netmask of 255.255.255.255. ARP answers only for the gateway, for the metadata server, and for link-local addresses, so all traffic goes to the gateway. There is no broadcast between machines. | [netmasks](https://docs.cloud.google.com/vpc/docs/compute-instance-netmasks) |
| Gateway | The second address of the subnet, which is outside the netmask. It answers ARP but not ping. | [the same](https://docs.cloud.google.com/vpc/docs/compute-instance-netmasks) |
| Routes | Leases carry the classless static routes of [RFC 3442](https://datatracker.ietf.org/doc/html/rfc3442) (option 121): one to the gateway on the link, and the default route through it. A client that uses option 121 ignores option 3. Google's pages do not describe the option; leases that users published show it. | RFC 3442 |
| MTU | 1460 by default, up to 8896 when the network is set so. DHCP option 26 has it, and a system must follow it. | [MTU](https://docs.cloud.google.com/vpc/docs/mtu) |
| IPv6 | One /128 address by DHCPv6, and the default route by router advertisements. | [IPv6 addresses](https://docs.cloud.google.com/compute/docs/ip-addresses/configure-ipv6-address) |
| Public address | One-to-one translation outside the machine: the machine sees only its private IPv4 address. The IPv6 address is the public one. | [IP addresses](https://docs.cloud.google.com/compute/docs/ip-addresses) |
| Firewall | Outside the machine, and closed to incoming traffic until a rule opens a port. | [VPC networks](https://docs.cloud.google.com/vpc/docs/vpc) |
| Idle connections | Dropped after 10 minutes, so a quiet SSH session needs keepalives. | [general tips](https://docs.cloud.google.com/compute/docs/troubleshooting/general-tips) |

The [metadata server](https://docs.cloud.google.com/compute/docs/metadata/querying-metadata), 169.254.169.254, answers
HTTP requests that have the header `Metadata-Flavor: Google`. It is also the machine's DNS server and its
[time server](https://docs.cloud.google.com/compute/docs/instances/configure-ntp). Breenix takes the time and names
from it. It does not read the metadata: the public key and the name of the machine are put into the image when the
image is made.

## The image

`scripts/cloud/google-image` makes the disk and the tar file:

```sh
cp scripts/cloud/site.example ~/cloud-site && chmod 600 ~/cloud-site   # then fill it in
scripts/lanes.py run --task 'cloud image' --branch main -- scripts/cloud/google-image --site ~/cloud-site --out ~/cloud-image
```

The programs and the kernel are the ones of the disk of the x86-64 server. The rest differs:

- The disk has an EFI partition of 512 MiB, a BreenFS system, and a BreenFS file system for `/home`. The kernel starts
  from `/EFI/BOOT/BOOTX64.EFI`, so the firmware needs no variable. The sizes are fixed when the image is made
  (`--size-gb`, `--home-gb`): a larger disk leaves space at its end. Root can put another partition there with
  parted(8) and make a file system on it at once, but [the write fence](../metal/README.md#the-write-fence) lets it be mounted
  only to read. The BreenFS partitions of the system and of `/home` do not grow.
- The site file gives the account's name, its public SSH key, and the name of the machine. The image has no other
  account that can sign in. No image has the accounts, the keys, and the suites of our tests, and this one has none
  of the test programs either.
- sshd takes public keys only, and never root, as `/etc/ssh/sshd_config` says. If the root given with `--root` has
  that file, it stays as it is, with its port and all else, and otherwise the image gets ours. The login on the serial
  console needs a password, and without `OPERATOR_PASSWORD_HASH` there is none, so that nobody can sign in there. The
  machine makes its SSH host key at its first start.
- Names and the time come from the metadata server.
- There is no login screen, and no login on a terminal other than the serial console.
- `nginx` and `certbot` are links to `teapot` and `waxseal`, our web server and certificate tool, and so are the names
  of their manual pages. A sync leaves the links alone. It takes the programs by their own names.

The account is in `wheel`, whose members use `sudo` without a password.

Google's pages describe the upload and the start of a machine. They are not part of the script, and cost money:

```sh
gcloud storage cp breenix.tar.gz gs://BUCKET/
gcloud compute images create breenix --source-uri=gs://BUCKET/breenix.tar.gz --guest-os-features=UEFI_COMPATIBLE
gcloud compute instances create NAME --zone=ZONE --machine-type=e2-micro --image=breenix
gcloud compute instances get-serial-port-output NAME --zone=ZONE
```

## Updates

A machine that runs gets new programs and a new kernel in place, over SSH. It needs no new image for either.

**Programs, libraries, fonts, and manual pages** come with
[`bdev sync-userland`](../../tools/bdev/README.md#update-a-running-boxs-programs), without a restart. The machine's
configuration, `~/.config/breenix-devbox/HOST.json`, has `"cloud": true`:

```json
{
  "host": "HOST",
  "source": "/tmp/cloud/source",
  "cache": "/tmp/cloud/cache",
  "btest_path": "/usr/bin/btest",
  "cloud": true
}
```

```sh
bdev --host HOST sync-userland curl teapot                 # these programs, from Wonderland's main
bdev --host HOST sync-userland --commit origin/main        # all of them, and Breenix's own
```

The first sync after a new image is one with `--commit`, as the image does not say which Breenix commit its programs
are from. The machine keeps a record from then on. A sync sends the files that differ to `/bin`, `/sbin`, `/lib`, and
`/usr`. One with `--commit` and no names brings the new files of `/etc` too, as on every machine: a file that nobody
changed takes its new text, and one that somebody changed stays, with the new text beside it as `.factory`, and the sync
names it. So what the machine is there for, such as its services, a web site, or certificates, stays, as do `/home`,
`/root`, the rest of `/var`, and `/usr/local`. The sync ends with four lines that say which commit the programs, the
files of `/etc`, the kernel, and the toolchain are from.

A sync leaves out what the image leaves out, and `scripts/cloud/left_out.py` has the one list: the test programs, the
files of `/etc` that are this machine's own (its accounts, names, and servers), and the services that need a screen, a
home network, or a test.

**The kernel** comes with `update-kernel`, and a restart:

```sh
scripts/lanes.py run --task 'cloud kernel' --branch main -- scripts/cloud/update-kernel HOST
```

It checks that the machine's partition table is the one that `google-image` makes, that the running kernel has the
EFI partition where the table does, and that the machine's programs are not older than the kernel can run: when
`kernel/Cargo.toml` names a commit as `programs`, the programs of that commit or a later one go to the machine before
the kernel. Then it makes a new EFI volume, writes the used part of it to the EFI partition,
reads it back, compares it, restarts the machine, and waits until a new kernel answers. It fails when that kernel is of
another commit than the one it sent. The EFI partition is not mounted, so root may write to it while the system runs.
The partitions of the system and of `/home` are mounted, and nothing writes to them, also not through the whole disk. A
machine keeps no spare kernel. One that does not start again needs a new image.

The kernel first had this rule on December 27, 2026. An older one refuses the write, and changes nothing.

## In QEMU

`scripts/cloud/run-qemu --disk disk.raw` starts the disk on a machine that is like an `e2-micro`: an i440FX board with
PIIX4, UEFI, two processors, 1 GB, a virtio SCSI disk, a virtio network card, a serial console, and no screen.
`--interface legacy` gives both devices only the older interface, and `--queue 1024` makes their queues longer. QEMU's
own DHCP server knows neither the netmask nor the routes of Google's network, so the script changes its answers on
their way to the card. SSH is on port 2522 of the computer that runs QEMU.

`scripts/cloud/forgetful-disk` serves the disk from memory that a power cut empties: what the machine wrote and did not
flush is lost at random, in blocks of 4 KiB.

What was seen on December 26, 2026, with emulated processors:

| What | Result |
|---|---|
| Start | The login on the serial console, and sshd 6 to 7 seconds after the start of QEMU |
| Memory after the start | 922 MB free of 961 MB |
| Idle for 60 seconds | About 1% of the two processors |
| 200 MB over SSH, legacy and modern | The same checksum, 41 seconds up, 13 to 15 seconds down |
| Power cuts in the middle of writes | 1785 synced files (130 MB) intact each time, and both file systems clean, with up to 2870 blocks lost |
| `sudo poweroff` | Both file systems are committed, and QEMU ends after 4 seconds |
| `sudo reboot` | Refused, and the services came back, as the firmware's tables name no reset register. The kernel now resets such a machine through its chipset (`kernel/src/drivers/pc_reset.rs`), which has not been tried on one yet |

QEMU shows that the kernel follows the standards. These need the real machine: which interface and which queue sizes
its devices have, the clock that it shows to a guest, its firmware, its network's leases, and its speed.
