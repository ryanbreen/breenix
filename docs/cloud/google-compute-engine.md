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
| Network card | Virtio-net, PCI ID `1af4:1000`, subsystem ID 1. Checksum offload and segmentation offload can be used | `drivers/virtio/net_legacy.rs`, without offloads |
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
