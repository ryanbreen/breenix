# x86-metal: the bare-metal boot loop

`x86-metal` is a physical x86-64 server reached by UEFI HTTP boot. Kernels reach it over the network, its console
comes back over the management controller's serial-over-LAN (SOL), and the boot loop powers it off after a
test boot. This file is the target's contract: how a kernel is delivered, how the console is captured, the deadlines
and exit statuses, the machine service and its reaper, the boot record, the disk rule and the clean-room rule. The
tools are in `scripts/metal/`; their host tests are `tests/metal_tools_test.py`.
The staging tests require `mke2fs` and `debugfs` from e2fsprogs: install with
`brew install e2fsprogs` on macOS or `sudo apt-get install e2fsprogs` on Debian/Ubuntu.
Run `python3 tests/metal_tools_test.py` in the checkout, including in the metal build
container. The tests resolve distribution sbin directories and Homebrew's keg even
when those directories are absent from `PATH`; a missing tool stops the runner with
its prerequisite and install command before any tests run.

Private values stay out of this repository. The management controller's address and account, the boot URL and the
site's identifiers live in the **site file** (`BREENIX_METAL_SITE`, default `/etc/breenix-metal/site.env`, mode
0600, inside the service container only). Instance names and paths on the boot host live in the **host file**
(`BREENIX_METAL_HOST_ENV`, default `~/.config/breenix-metal/host.env` on the boot host).
`tests/metal_tools_test.py` fails if an address, a MAC address or a home-folder path appears in the tools or here.

The R240 is a development machine that stays on and is updated in place (operator, Dec 23 2026; this replaces
ruling S27). Sync changed programs without a reboot, and send a changed kernel, from an unmerged branch if needed,
with `metal-run install-persistent --kernel-only`; a paired install or network recovery is only for a disk format
change, a boot manager change, or a repair. One change has the machine at a time, for minutes, with its kernel and
changed programs built from the same commit, and it runs only the cases it can affect.

Build both before the machine's turn. Then send only what changed:

```sh
# On the Mac, before the turn. The last line it prints has the ID.
scripts/lanes.py run --task 'R240 kernel' --commit SHA -- scripts/metal/metal-build-local --host HOST --kernel-only
# On the boot host, if the kernel changed. It reboots the machine.
python3 ~/.local/share/breenix-metal/metal-run install-persistent --kernel-only --prebuilt ID
# On the Mac, the commands that changed in Wonderland. With --commit SHA, it brings the whole system to that commit.
bdev --host ALIAS sync-userland
```

A kernel whose `kernel/Cargo.toml` names a commit as `programs` needs the programs of that commit or a later one on the
machine first. The live flash asks the machine, and stops with one line when they are older; run the `bdev` line above
with `--commit` before it. It asks the same of the Rust toolchain that is selected there, by that toolchain's C
library. `--recovery` cannot ask, as the installed system does not run: flash the programs with it.

A suite boot with a fresh test root (`metal-run boot --suite`) is for a sweep, or for a case that could damage the
installed disk.

## Layout

The Mac caller can select the builder from the boot host's load with
`metal-boot-auto`: prefer the host below its build CPU limit, otherwise build
on this Mac. The always-on boot host keeps the machine service, lease, private
staging, serving and evidence. Direct `metal-run boot` callers build on the host.

| Where | What |
|---|---|
| The boot host | An always-on Linux host on the server's network segment. It runs the service container, the build container, the x86 gate VM and its own x86 build container (`docs/boot-path.md`, "Shared host slots"); its user account holds `metal-run`, `metal-build` and the slot and artifact helpers `metal-build` runs with (`~/.local/share/breenix-metal`). No package or service is installed on its operating system. |
| The service container | A small container on the host's shared CPUs (not the CPUs reserved for the x86 gate) with a low memory limit and autostart. It holds the tools (`/opt/breenix-metal`), the site file, `breenix-metal-machine.service`, each boot's driver as its own transient unit (`metal-boot-<id>`, memory ceiling 256 MB) and the authoritative boot store (`/var/lib/breenix-metal`). A proxy device publishes its HTTP port on the host's LAN address. |
| The build container | A container on the host's shared CPUs (its cpuset is the shared CPUs, outside those reserved for the x86 gate VM) at the lowest CPU priority, with its own memory limit and autostart. A metal build is a private clone per boot, built under one of the container's `metal-build` slots and removed afterwards. Its slots are its own: no x86 gate lease covers them, so a metal build does not wait on an x86 gate build or boot, and the gate VM's timing runs do not share their cores with it. `scripts/host-slots.py` sizes the slots to the container: its CPU count over each build's 4 Cargo jobs, bounded by its memory limit over 4 GiB a build. It holds the pinned toolchain, a clone of the repository, the pinned Rust fork and the metal artifact cache. |

Only the machine service talks to the management controller, through one queue: at most one request in flight, at
least two seconds from the end of one request to the start of the next, power requests ahead of the rest.
claim-lint:ok: the queue is `Queue` in `scripts/metal/metal-machine`, and `tests/metal_tools_test.py` checks the spacing and the ordering.

## Delivery

The server's firmware HTTP boot device has a **fixed URI**, set once in the BIOS; it takes its own address by DHCP,
so the network's DHCP server is left as it is. Each boot changes what that URI serves, not the BIOS.

The firmware boots only a bare EFI binary (`application/efi`) over HTTP: it refused the RAM-disk image and ISO forms
on `HEAD`, before a `GET`, and fetched and started bare `metal-hang.efi`. claim-lint:ok: 7 of 7 RAM-disk and ISO
boots refused and 4 of 4 bare-EFI boots fetched, in "Measured". The pinned bootloader, though, loads its kernel,
`boot.json` and `ramdisk` from the FAT file system on the device it was itself loaded from. So a Breenix boot
serves **`boot.efi`**: the delivery stub, `metal-efi-stub` (`scripts/metal/efi-stub`), with the boot disk appended.

- **The boot disk** is a GPT disk with one FAT EFI system partition holding the bootloader as
  `efi/boot/bootx64.efi`, `kernel-x86_64` and `boot.json` (copied out of the kernel build's UEFI image) and
  a boot intent as `ramdisk` for disk-root boots: `BREENIX-BOOT 1` (the target) before the persistent install,
  `BREENIX-BOOT 2` (the target and the test root's partition GUID) on its layout ("Boot intents and root
  selection"). The same target is written into the fresh physical ext2 root before boot. An install boot's disk
  also carries `persist.cfg` and `persist.dat` ("Install and upgrade").
- **The stub** is a PE32+ EFI application written only from the UEFI and PE/COFF specifications. `metal-build`
  builds it from the deployed tools' copy, not the commit's, so any commit's kernel is delivered the same way. The
  image step (`stub_efi` in `scripts/metal/metal_image.py`) appends the disk as a read-only section, `.bimg`, and
  fills in a record in the stub's data with the disk's distance from the record and its length.
- **At boot** the stub registers the disk with the firmware's RAM disk protocol (`EFI_RAM_DISK_PROTOCOL`, as a
  virtual disk) when the firmware has one; otherwise it installs a read-only Block I/O protocol and a RAM disk
  device path for the disk itself. It connects the disk's controller recursively, so the firmware's partition and
  FAT drivers bind to it, finds the file system whose device path extends the disk's, and loads and starts
  `\EFI\BOOT\BOOTX64.EFI` from it by device path. The bootloader's own device is then that FAT volume, and it
  finds its files there unchanged.
- **Its lines** start `metal-stub:` and go to COM1, the SOL UART: the firmware vendor and revision and the disk's
  size, which path attached the disk, the drivers' connection, the volume, and `starting the bootloader`. A step
  that fails prints `metal-stub: FAILED: status ...` and halts; the driver ends the boot there as a delivery failure
  (exit 2).

The Enterprise licence remains ruled "not yet". The RAM-disk and ISO probe payloads (`hang-img`, `hang-iso`) remain
for re-probing the firmware's image forms.

The image server (`metal-http`) has a firmware route. While a boot has an image staged that has not yet been sent in full,
the route answers `HEAD` and `GET` (whole, or one byte range per request: `206` with `Content-Range`, `416` for a
range it cannot satisfy), and a transfer that breaks off can be retried. Once the whole file has been sent, in one
response or across ranges, and while nothing is staged, the route answers 404, so a machine that resets cannot boot the same image again and a stray
power-on boots nothing. Requests and transfers are logged without the client's address. A boot can also stage its
file behind a `302` from the route to a name beside it (`--serve-as boot.iso`), for probing whether a firmware types
images by the URI's name. claim-lint:ok: the single-transfer rule is `scripts/metal/metal-http`, exercised by six
HTTP tests in `tests/metal_tools_test.py`.

The separate `/breenix/probe.bin` route serves the known file used by the production TCP fetch probe.
Fetching it does not consume or alter the firmware image transfer.

**Only the firmware may fetch or `HEAD` the boot URL while a boot runs.** The proxy hides the client's address,
so the driver takes the first request after power-on as the firmware's: a probe would end the POST measurement early,
and a `GET` would take the boot's one transfer. claim-lint:ok: one L0 fault test's probe did both; its POST entry
was removed from `post-times.json`.

The boot loop’s default mode starts the framebuffer console with getty on its six
virtual terminals. It waits for the login prompt. x86 desktop requests are refused
with a plain line and use that console instead (S36).

## The console

SOL reads the server's console UART, COM1 at I/O port 0x3F8. POST and firmware text reach it (BIOS console
redirection on COM1), and so do the delivery stub's and the bootloader's lines.

**The kernel log follows the console rule** (`select_log_port` in `kernel/src/serial.rs`), decided before the
kernel's first log line is written out:

1. The 16550-class UART the firmware's ACPI SPCR names in I/O space (`read_spcr_port` in
   `kernel/src/arch_impl/x86_64/acpi.rs`, from Microsoft's published SPCR specification).
2. Without a usable SPCR, under QEMU (fw_cfg present), COM2, apart from the user console on COM1.
3. Otherwise COM1, where the firmware and the bootloader already print.

The kernel reports the choice as `[console] uart <port> source=<fw_cfg|spcr|default>`. When the log shares COM1 with
the user console, whole log lines move from the log ring into COM1's transmit queue as kernel units, with CR LF line
ends for the remote terminal: the UART has one writer, and output from userspace or the kernel's serial console
starts a fresh line rather than landing inside a log line (`queue_log_line`). A boot-path stage line is still never
dropped by the ring (`log_ring`). Ordinary ring overflow emits
`[log: N bytes dropped; M lines; source=serial-ring]` in serial order, including a final loss with no later
producer. TTY records synchronize the older kernel records into COM1 first, so a final suite marker
follows their loss reports. Counts cover whole discarded records, their newline-delimited lines (including a final partial
line), and their UART-expanded bytes. Draining publishes pending counts before later records. Terminal
output flushes discard only terminal bytes from COM1, preserving kernel records and their line boundaries. claim-lint:ok: 0 of 683 kernel-side lines split in first-light boot
20261017T040009Z-metal, in "Measured".

The driver clears any stale SOL session, opens one in a tmux pane it owns, and powers on only after the session's
banner has arrived in its capture files. The pane is held silent until its output is piped to the capture, so
`serial.raw` receives SOL stdout and stderr through a blocking pipe and `tee`, before the terminal or tmux processes them, banner first. SOL stdin remains on the pane for input; reconnects append to the same capture. `serial.txt` is that text with VT100/ANSI sequences
and NULs removed, CRLF and lone CR made LF, and cursor positioning made a line break; `serial.ts` gives each line's
arrival time and byte offset. A dropped session is reopened within two seconds and recorded as a `console-gap`; a
boot with a gap ends with exit 137 and is not evidence. claim-lint:ok: `spawn_console` and `heal_console` in
`scripts/metal/metal-boot`; the cleaner's rules are five tests in `tests/metal_tools_test.py`.

## Starting and ending an operator session

For the persistent install, `metal-run boot --persistent` starts an operator session with no deadline ("Persistent
sessions"); a session at the machine starts with the power button. A console session on a test boot is
started with the boot host command below. Vigil's Boot control does not yet
offer Console sessions; that application control remains to be built.

```sh
metal-run boot --mode console --session
metal-run follow ID
metal-run stop ID
```

Keep the returned boot ID: `follow` shows the driver's progress log and `stop` ends that session immediately,
then powers off through the normal driver cleanup. `follow` is read-only; the repository does not yet offer
operator typing over SOL while the driver owns it. At the machine, use the monitor and USB keyboard
once their console support has landed. The login credentials are in the operator's private credential store;
ask an agent to locate them. A session leaves the login prompt and typing to the operator. It never types the
automated login challenge. SOL and the local keyboard feed the same console TTY.
claim-lint:ok: `tests/metal_session_test.py` checks that the session driver sends no challenge.

**The power button boots the persistent install, and only that.** On the persistent layout the boot manager asks
the lab, which takes the lease for a persistent session when no boot holds it ("Persistent sessions"). Before the
persistent install, or when a test boot holds the lease, a power-on at the machine has no image to fetch and the
reaper turns it off. A console session on a test boot is started through the machine lease, not the power button.
claim-lint:ok: the unstaged image-server contract in "Delivery", the stray-power-on cases in
`tests/metal_tools_test.py` and the adoption cases in `tests/metal_persistent_test.py`.

A session ends after **30 minutes without console input**, **four hours from power-on**, or `metal-run stop ID`.
An observed power-off also closes the session at the next running-machine poll (30 seconds).
The kernel timestamps input on TTY 0, including editing and control characters from either source. Output does
not reset the clock: kernel census lines, a busy program and SOL traffic cannot keep a session alive. At expiry,
the kernel emits the one-shot line `[console] input idle 30 min`; the driver powers the machine off and releases
the lease. The reaper honours the same four-hour ceiling even if the driver fails; a dead driver is still reaped
promptly. The boot record has kind `console-session`, is evidence-ineligible, and is never scored because its
capture holds the operator's typing. Captures remain in the private boot store.
claim-lint:ok: `tests/metal_session_test.py` checks the deadline, record kind, scoring refusal and reaper;
`tests/console_input_activity.rs` includes the kernel input clock's expiry-boundary and one-shot tests.

The input-clock worker emits a serial-only `[console] input clock alive` pulse each 30 seconds until expiry.
If that pulse disappears for more than 120 seconds after handoff or the last pulse, the driver ends the boot as
hung through its normal power-off cleanup, even if other serial output continues. This bounds a stopped clock
or an idle line lost during SOL recovery without treating a quiet login prompt as a hang.
claim-lint:ok: the worker in `kernel/src/tty/input_clock.rs` produces the pulse; `tests/metal_session_test.py`
checks the missing-pulse boundary and powered-off reading.

Sessions, measured console boots, default boots and suites use the physical disk root.
A per-boot `BREENIX-BOOT 1` payload selects the target and console idle/replug
choice without rewriting the installed filesystem. It is consumed before disk
root discovery and does not become a RAM block device. Console tests require
`[console] input preparation: replug requested by intent`; sessions request no
replug. A short session can use `--session --idle-minutes 2`.

Staging writes `console idle=2` to the boot target and checks its readback. The range is 1 through 240 minutes;
the four-hour ceiling still applies. Disk-root sessions use the per-boot idle choice, 30 minutes by default.

## The screen console

The screen console (`kernel/src/console`) draws a text console on the firmware's framebuffer, the display on the
server's VGA port. x86 kernels run it, QEMU's included, and ARM64 kernels run the same code on their displays.
On x86 its lines keep the `[fbcon]` tag and `/proc/fbcon/check` the text below, which this boot path measures.

- **One grid, any writer.** Kernel log records (INFO and above) and the console TTY's output, echo included, are
  written as text into a retained character grid, sized by the font size rule (`docs/console/contract.md` section
  2; size 16 and 146 by 42 cells at 1024x768): one byte per cell, rows in a ring so scrolling moves no text, the
  cursor, and a generation. Writers take its lock with interrupts masked for one record or one write, so log records
  from interrupt context reach the screen too; a write is dropped, and counted, only if the lock stays held for
  milliseconds. A log line starts its own row, as it does on the UART. TTY output is interpreted as a terminal
  does: CR, LF, BS, HT, autowrap, and the CSI cursor and erase sequences.
- **One screen writer.** The `console` kernel thread (normal time-sharing, sleeping between passes) looks at the grid each 20 ms, draws the rows that
  changed into a RAM shadow of the framebuffer, and copies only those rows' pixels to video memory, one text row with
  interrupts masked at a time. Drawing does not read video memory. A display owner's `fbdraw` flush and pixel
  read take the same row token, so they do not interleave with the console's rows. When a process takes the display
  (`sys_take_over_display`) the console stops drawing.
- **The log on the screen.** The console starts in init's session. While it is there, or in no session, records of
  INFO and above are drawn; while another session has it as its controlling terminal (a getty and its login), kernel
  records stay off the screen, warnings and errors included, until a panic (ruling DEV-235), so the login screen
  and the user's session show only their own output. When that session ends
  the full log comes back. Serial keeps each record.
- **Write-combining.** Each CPU programs the same page attribute table in its per-CPU init, before it is online:
  entry 1, power-up write-through and unused by the kernel, becomes write-combining (Intel SDM Vol. 3A, "Page
  Attribute Table (PAT)"), following the SDM's cache-disable and flush sequence. Before the other CPUs start, the
  boot CPU finds the PCI display function whose memory BAR holds the framebuffer (it must be prefetchable) and walks
  the present page-table entries: each leaf mapping part of that BAR, wherever it is mapped, selects entry 1, and a
  large page that maps it only in part is split first so memory beside it keeps its type. The SDM does not support
  one physical page mapped with different types, so the physical memory map's alias is changed too.
- **Read back.** At kernel idle, and for each root-only read of `/proc/fbcon/check`, the render thread reads video memory back
  and compares it with the shadow and with the pixels the font gives for the text each row was drawn with
  (`raster::expected_intensity`, which shares only the font with the drawing code). `/proc/fbcon/check` prints
  `fbcon check: shadow and screen identical, <n> glyph cells match the font` (or how many pixel rows and pixels
  differ), the shadow's SHA-256, and `fbcon row: <text>` for each non-blank row on the screen.

The `fb-console` milestone's stages are the console's lines: `[fbcon] framebuffer in display BAR:` (geometry, format,
the function and its BAR), `[fbcon] aperture mapped write-combining:` (the PAT entry, the CPUs holding the layout,
and the mappings changed), `[fbcon] console tty and kernel log on the screen:` (after the first full redraw, with its
time) and `[fbcon] screen read back identical:` (pixel rows, glyph cells checked against the font, the shadow's
SHA-256).

## Interrupts, time and processors

The kernel takes one path on each firmware it boots on, QEMU's included (`kernel/src/arch_impl/x86_64/irq.rs`):

- **The controller comes from the MADT.** When it describes an I/O APIC and a local APIC, and no structure the
  kernel cannot honour, the ISA interrupts are routed through the I/O APIC with the MADT's interrupt source
  overrides (polarity and trigger from their flags, else from the ELCR), the 8259s are masked, and each CPU's local
  APIC runs the scheduler tick at 200 Hz in the mode the processor offers (x2APIC when CPUID has it, as this
  machine's firmware already hands over). The kernel prints `Interrupt delivery: x2APIC + IOAPIC; 8259 masked` and
  an `[irq]` line with the controller counts. Otherwise the 8259 and the PIT deliver, on the boot CPU only.
- **PCI INTx is not guessed.** Which I/O APIC input a function's INTx drives is ACPI `_PRT`, which the kernel does
  not interpret. The config-space Interrupt Line is trusted only on QEMU's PIIX and ICH9 machines; elsewhere a
  driver that needs an interrupt uses MSI (`kernel/src/arch_impl/x86_64/msi.rs`, from the PCI Local Bus
  specification and the Intel SDM): one vector from 0x50-0x5f per function, delivered to the same CPU as the I/O
  APIC's routes, unless the FADT's boot flags forbid MSI. AHCI, which completes on INTx, does not attach where the
  routing is unknown. The e1000 driver uses MSI on functions that have it (QEMU's 82574L).
- **NMI.** Each CPU programs the local interrupt pin the MADT's Local APIC NMI structures name (LINT1 on this
  machine) for NMI delivery, so the BMC's NMI reaches the kernel. An NMI that is not one of the kernel's own TLB
  shootdowns prints `[nmi] external NMI #<n> cpu=<n> apic_id=<n> rip=... cs=... rflags=... rsp=... port61=...`
  straight to the log UART, taking no lock, at most 16 times per boot. The driver's NMI to a hung boot
  (step 8 below) records the interrupted state of each CPU it reaches; delivery to other CPUs is not implied.
- **TSC.** PIT channel 2 measures the TSC as before. CPUID leaf 15H (crystal times ratio) or, without a crystal,
  leaf 16H (base frequency) supplies a candidate rate, which is used when the PIT agrees within 200 ppm; otherwise the PIT's
  measurement is the rate. `[tsc] pit=... cpuid-16h=... apart=... using=...` records the choice, and a second
  line the rate the FADT's PM timer implies, as an independent check.
- **The FADT** is read once before calibration: `[acpi] fadt rev=... sci=... pm_timer=... reset=... boot_arch=...
  msi=...`, after the `[acpi] tables:` census of the tables the root table lists.
- **Processors.** Each processor the MADT lists as enabled is started with INIT-SIPI-SIPI in MADT order; the kernel
  prints `[smp] online=<n> reported=<n>` and, when they match, `[smp] every reported CPU is online`. claim-lint:ok:
  the marker text is the catalog's, from `report_bring_up` in `kernel/src/arch_impl/x86_64/smp.rs`.
- **Ticks on each CPU.** Each CPU measures its own LAPIC timer's countdown against the TSC as it starts it. At
  `[metal] kernel idle` a census thread pins one thread to each CPU in turn, which spins there for 500 ms with preemption
  off and interrupts on, completing one window before starting the next so other CPUs remain available to userspace.
  Retry and reschedule interrupts use separate gates. IPIs explicitly sent through the timer gate are counted per
  destination (`TIMER_GATE_IPI_SENT`). Each `[timer] cpu<n>` line gives the measured rate and the range the ticks
  taken lie in (gate entries less IPIs sent, to gate entries). `[timer] tick rate agrees with the TSC` follows
  when each CPU's rate is within 5000 ppm of 200 Hz and each range is within 2 ticks of the expected count, and
  `[smp] timer ticks on each online CPU` when each range is. The census runs only where the idle marker prints
  (no fw_cfg). It is the `smp` milestone's last stage, so the driver ends a default boot there.

## The network port

The server's onboard controller is a Broadcom BCM5720: two ports, each its own PCI function with its own DMA
engines, MAC and PHY. `kernel/src/drivers/bcm5720` drives one function per port and is written only from Broadcom's
"BCM5718 Family Programmer's Reference Guide" (5718-PG107-R, which covers the BCM5719 and BCM5720), the PCI
specifications and IEEE 802.3 clauses 22, 28 and 40; its comments cite the guide's section and page for each value.

- **Which ports attach.** Each function attaches, with or without a link at handoff, and is an interface: `eth0` is
  the first PCI function and `eth1` the second. A thread of each port waits for its first link, and one without a
  cable makes no other wait. An attach that fails is tried again after 10, 20, 40, and 80 s. After the fifth
  the port is left alone until the next start, and the log says so. A port for which no thread can be made is
  stopped, and the log says that too. The memory of a port that has started is given back only
  once the card has confirmed its reset, and is kept for good if it does not. The thread reads
  the PHY without the lock that receive and transmit take, since an MDIO transaction takes much longer than a
  frame. Whether the reset of one function disturbs the link of the other has not been measured.
- **Reset.** The guide's device reset procedure, including its handshake with the controller's bootcode through
  the firmware mailbox in internal memory: the driver writes the magic value before the core-clock reset and
  waits for the bootcode's answer. The management firmware's routing bits in the EMAC and Mode Control registers
  are kept as it set them, and the management processor's register block, which the guide does not specify, is
  not touched.
- **Initialization.** The guide's initialization procedure, step by step, with one host send ring (64 entries), one
  standard receive producer ring (64) and receive return ring 0 (128), each ring, the status block and each
  buffer in a page of its own. Interrupts are MSI through the local APIC (`kernel/src/arch_impl/x86_64/msi.rs`).
  The driver remembers a completed firmware negotiation across the bootcode
  handshake. If PHY control still enables ordinary autonegotiation after the
  reset, the driver lets it continue through a transient status change. The
  worker requires a fresh negotiated link before enabling network service.
  Without a usable handoff or current resolution, the PHY is reset and
  advertises 10, 100 and 1000 Mb/s; the loopback step requires current link-down
  (two reads of latch-low status) before restarting negotiation and fails if the
  link remains up after 1500 polls. Those polls include 15 ms of explicit
  delays plus two MDIO reads per poll, so the error's "15 ms" describes the
  explicit delay budget rather than elapsed time.
  PR #1795's five hardware attempts exercised the retained-link path; they
  did not exercise loopback fallback or establish that carrier survives a
  PHY software reset on hardware. The host register model assumes carrier
  survives reset to exercise stale latch-low handling; that is a model
  scenario, not a measured hardware defect.
- **Production rings.** A send-ring slot owns a separate DMA buffer until the
  controller's send consumer index retires it; a full ring returns backpressure.
  MSI acknowledges the device and raises NetRx. The bounded bottom half copies
  a received frame, replenishes its buffer, updates the return consumer and
  rearms interrupts with a status-block race check. Protocol delivery takes place
  outside the port lock, so replies can transmit. Startup returns buffers held by
  frames queued during link negotiation before DHCP begins; those frames do not
  count toward the runtime receive marker, which requires a subsequent MSI.
- **Addressing.** On physical x86 the stack starts without an address. A network
  thread waits for carrier, acquires a DHCP lease, and maintains it across renewal,
  expiry and carrier loss. An unanswered first DISCOVER is retransmitted after
  four seconds. Configuration and resolver addresses come from the live lease;
  the staged RAM disk links `/etc/resolv.conf` to `/proc/net/pnp`.
- **Connectivity.** After acquiring a lease the thread resolves the gateway by ARP,
  sends ICMP echo requests, and requests an A record from the lease's nameserver, a turn of
  this at each of its rounds, one a second, so that neither its carrier nor another port waits.
  The `dhcp-gateway` stages report the lease and the actual ARP, echo and DNS replies.
  Probe mode additionally fetches `/breenix/probe.bin`, a known 128 KiB file served
  independently of the firmware payload, over TCP and checks its SHA-256. Its URL
  and expected digest are written into the guest's site file during staging.

The driver implements no driver/APE handshake and never resets or writes APE state. The published guide
documents the APE register window but supplies no driver/APE handshake protocol; the bootcode reset mailbox
handshake above is retained. The coordinator's 2026-10-17 ruling accepts this policy with hardware coexistence
proof: the dedicated management controller must answer status polls throughout a boot that brings
the NIC up and exchanges traffic, and after that boot. The private evidence records the poll interval, responses
and boot verdict. Packet exchange or management power-off alone does not establish that proof. claim-lint:ok: #1707
coordinator ruling of 2026-10-17 defines the APE policy and the hardware experiment required to accept it.

The `nic` milestone's stages are the driver's lines: `[bcm5720] found`, `[bcm5720] reset complete`,
`[bcm5720] link up 1000 Mb/s full duplex`, `[bcm5720] frame sent:`, `[bcm5720] first frame received` and
`[bcm5720] reply received:`. The last is the default mode's final marker.

Measured on the lane's boots (in-progress evidence, not main's code), in the default mode with the RAM-disk image.
The uncabled function reported no link at handoff and was left alone; the cabled one attached with MSI vector
0x50, and its bootcode answered the reset mailbox in 201-202 ms. The guide's register table gives the Receive BD
Initiator's reset value as Enable, but the driver found it disabled (0x0) after the reset in 3 of 3 boots that
recorded it; the first boot, which left it as found, received no frame into host memory while the MAC counted 28
broadcast frames in. With it enabled, `20261017T104536Z-metal` (046f9264) and `20261017T105217Z-metal` (daf298b1)
ended with exit 0 at the `nic` milestone's last stage: link at 1000 Mb/s full duplex 3.6-3.8 s after
autonegotiation started, the DISCOVER consumed and counted by the MAC (346 octets with the FCS), received frames, and
a DHCPOFFER for the transaction 4018-4024 ms after the first send. These earlier boots allowed status polling
to service receive rings, so they do not prove MSI delivery. In both, the offer answered the retransmission
sent 4 s after the first DISCOVER. claim-lint:ok: 2 of 2 boots with every `delivery`, `first-light`,
`interrupts-time`, `smp` and `nic` stage, scored with each boot's own definition copy; 3 of 3 boots that recorded
the initiator's value.

## One boot

`metal-run boot` (on the boot host) starts the driver as `metal-boot-<id>` in the service container and returns once
the unit runs, so the caller's ssh session can end. The driver first waits up to 4 hours for the build to deliver its
inputs ("Gets its payload" below), with `building` in `claim.json` and no place in the queue: other boots, and a
resting session, use the machine meanwhile. Payloads without a build go straight to the queue. The driver then:

1. **Queues for the lease** (FIFO admission under `lease.lock`, one holder at a time). Unattended boots wait
   up to 240 minutes by default; `--wait MIN` sets a shorter bound (more than zero through 240).
   `--no-wait` returns after detached launch and does not bypass the queue. Launch output and `claim.json`
   name the holder, queue position and deadline; `lease.json` mirrors the ordered `queue.json`, also exposed by
   `metal-run status`. Cancelled, dead and expired waiters leave the queue. A boot that waited keeps its one
   boot record and runs normally, without a refusal record. A timed-out wait or quarantined lease returns 75.
   The powered lease carries the boot id, the driver's unit, a heartbeat refreshed each 5 s and, from power-on,
   the attempt's absolute ceiling. `metal-run` asks a resting session to yield once the boot is queued, and a boot that
   uses the SMB server waits here for `smb-restart` to clear its old acknowledgments.
   claim-lint:ok: tests/metal_boot_queue_test.py exercises the build wait, FIFO handoff, cancellation, bounds and launch output.
2. **Gets its payload.** The delivered inputs are checked and assembled under the lease, because the image names the
   disk's current layout. A host build is the default. For a Mac build,
   `metal-build-local` builds and uploads the payload, and
   `metal-run boot --prebuilt ID` verifies its complete
   inventory, kernel commit, tools commit, mode, features and suite before launch
   and again before staging. The driver verifies it once more before configuring
   the root. A mismatch refuses the payload, retaining a reason in the private
   refusal log or boot events. Mac records add `builder: mac` to `run.json` and
   `metal-run.json` and retain `manifest.json`. Automatic choices add `buildChoice`
   to both records, including host builds. Direct host-build records keep their
   existing schema. On the host path, `metal-build` runs in the build container: a private clone of the commit,
   the pinned Rust library snapshotted into the tree as the x86 gate does,
   then, under one `metal-build` lease, userspace and the ext2 root through `scripts/gate-artifacts.py --metal`, the
   production kernel (no features; an xHCI fault boot's kernel adds only `xhci_fault_inject`) and its UEFI image,
   and the delivery stub from the deployed tools, each refused on
   any warning. The metal mode builds userspace once on an exact artifact miss, using persistent Cargo targets. It is
   content-keyed, including the deployed artifact builder's contents, in the container's own cache under
   `metal-artifacts/` with `built-once.json`. On a miss, `metal-targets/<toolchain-key>/` holds separate
   programs and libc targets, mounted into the build's private namespace at the usual workspace paths.
   Compiler identities, the Rust library pin and target specifications select the pool. A directory lease
   covers timestamp reconciliation and the build, so concurrent builds sharing a pool serialize there.
   Byte-identical source inputs retain their recorded timestamps across clones; changed inputs receive
   the current time after the lease is acquired. Cargo decides which binaries need rebuilding. Archive
   cleaning records libc.a's cleaned digest and preserves its timestamp only when those bytes are unchanged,
   including when Cargo republishes the original staticlib. Targets and artifacts share
   the cache's LRU eviction budget (`BREENIX_GATE_CACHE_GB`, default 12 GiB) and free-space floor
   (`BREENIX_GATE_FREE_GB`, default 15 GiB). Active leases can temporarily exceed the budget; pruning
   before and after builds, including failures, removes idle entries. The x86 gate reads
   only its own `artifacts/<key>/verified.json`, which it publishes after its second, comparing build, so it does not
   take a metal build as verified. The slot and artifact helpers are the deployed tools' copies, so a
   commit builds the same way whatever its own copies say. `build.json` records the phase timings (`slot_wait`,
   `userspace`, `kernel`, `stub`), the CPUs the build ran on and its Cargo jobs. The inputs are streamed into the boot's stage folder; the driver assembles the boot disk,
   reads each component back out of it, appends the disk to the stub as `boot.efi` and records sizes and sha256s.
   The commit's definition files (`docs/metal/boot-path.json` when it exists, `docs/boot-path.json`,
   `xtask/src/boot_stages.rs`, the x86 stage export) are copied into the boot's `definition/`. Test payloads need no
   build: `metal-hang.efi` (below), or an empty stage.
3. **Pre-flight**, read-only: the power state, the boot override clear, the controller's console
   settings, the HTTP port's link (only while the machine is on: the port has no standby link when it is off, and the
   firmware's image request shows the link during delivery), and the BIOS settings of the one-time setup. It records
   the baseline boot progress and POST code, so a state left from an earlier power cycle is not read as this boot's.
   Inventory-on-restart must be disabled too, including after an interrupted setup.
   A failed check ends the boot with exit 2 before power-on; failed pre-flight power-off quarantines the lease.
4. **Stages** the payload, or makes sure the route answers 404.
5. **Opens the console** and waits for its banner (20 s, one retry, else exit 2 before power-on).
6. **Points and powers**: before the persistent install, a one-time `UefiHttp` boot override, read back, then power
   on; on its layout, power on alone, and the boot manager starts the test loop ("Test boots on the persistent
   layout"). Power-on starts the deadlines' clock.
7. **Watches** the console, the image server's log and paced reads of boot progress and the POST code (every 10 s
   during POST, every 30 s after). Host-side facts go to `events.jsonl`; phase lines (`==> POST code 0x41 · 19 s`,
   `==> Fetching boot image · 212 of 312 MB`) go to `console.log`, written from fixed templates that carry no address,
   path, host name or identifier.
8. **Decides and stops.** A started kernel (or test payload) that hung gets an NMI and 5 more seconds of capture
   first; then ForceOff, polled until the power state reads Off. A power-off that does not read Off within 60 s
   quarantines the lease.
9. **Cleans up**: the override cleared, the route back to 404, SOL closed, `delivery.json` written, `exit-status` and
   then `ended`, the next sequence number in `finished.jsonl`, the stage folder removed, the lease released.

claim-lint:ok: the steps are `Driver.run` in `scripts/metal/metal-boot`; L0's boots exercised each exit path listed
in "Measured".

## Deadlines

| Phase | Liveness | Ends the boot when | Exit |
|---|---|---|---|
| Power-on to the image request | Firmware text, POST code, boot progress | The POST budget passes with no request; or a boot-progress state new since power-on reads "No bootable devices" | 124, 2 |
| The request was refused (no image staged) | — | 30 s of capture after the 404 | 2 |
| Download | Bytes moving in the server's log | No bytes for 15 s; not complete 60 s after the first byte; a complete transfer with the wrong sha256 | 2 |
| Download to bootloader | `UEFI bootloader started` (a test payload: its own line); increasing byte counts from `metal-stub: suite staging progress:` | 60 s after transfer or the latest advancing staging line; a 600 s staging cap from transfer; the delivery stub's `metal-stub: FAILED` line | 2 |
| Bootloader to handoff | New console bytes | 120 s of silence | 124 |
| Kernel (after `Jumping to kernel entry point at`) | New console bytes | 120 s of silence; a `fatal` pattern from the boot's own definition (stopped 5 s later, so the backtrace lands); a reset: a second bootloader banner, an image request after the transfer, or a non-empty POST boot-progress state. Under S26, `None` or empty progress records `boot-progress-unknown` with the selected management reading; POST state, POST code change, second bootloader banner or new image request within 60 s confirms a reset timed at that unknown reading. Without confirmation, stages continue to decide the boot. claim-lint:ok: S26, #2526 and tests/metal_boot_progress_test.py define the unknown-state contract. | 124, 1, 1 |
| Mode finished | The mode's final marker, from the boot's own `docs/metal/boot-path.json`: the last stage of the newest milestone the mode measures, a stub milestone excepted (tests mode: `USERSPACE TEST REPORT DONE`) | Boot mode: 5 minutes after handoff with the marker missing; suite mode: 7 minutes, and in a multi-suite boot 7 minutes from each suite's START; tests mode: 10 minutes | 0, else 1 |
| Whole attempt | — | 15 minutes from power-on, 22 for a suite and 7 more for each further suite of a multi-suite boot, 25 for tests mode (enforced by the reaper as well) | 124 |

Suite staging counts bytes processed across the write and readback passes.
The stub reports at 8 MiB or five seconds between lines while firmware I/O
advances. The driver renews the deadline when the count advances and the
reported total matches the staged image.

**The POST budget** is 10 minutes from power-on until three power-on-to-request intervals are measured, then twice
the longest of them (`post-times.json` in the boot store; the measured values are in "Measured", below). A POST
slower than the budget is stopped and recorded as a 124 with its last POST code: a measured stall to re-time, not a
kernel fault.

## Exit statuses

| Exit | Meaning | Evidence? |
|---|---|---|
| 0 | The mode's final marker arrived | Yes: scored |
| 1 | A fatal line, a reset after the kernel started, or the mode's deadline with stages missing | Yes: scored, falls short |
| 2 | Delivery failed: pre-flight, no console, no request, no image staged, no bootable device, a broken or slow transfer, or no bootloader | Yes: the `delivery` milestone falls short |
| 124 | Hung: the POST budget, console silence, or the attempt ceiling | Yes: scored, falls short |
| 75 | No boot happened: the machine was busy and the caller would not wait, the lease is quarantined, or the machine service was not ready | No |
| 130 / 143 | Ended before power-on (cancelled, or the image build failed) / stopped by the operator | No |
| 137 | Capture incomplete: a console gap, or the driver died and the reaper or reconciliation ended the boot | No, whatever it printed |

The driver's exit status says why the boot ended; scoring the console against the boot's own `definition/` copy is
the measurement.

## The machine service and the reaper

`breenix-metal-machine.service` (`metal-machine`, `Restart=always`) owns the controller queue (a Unix socket the
driver, the reaper and the setup tool submit to), the sensor sampler and the reaper. It starts the image server, and
reports itself ready, only after **startup reconciliation**: before a boot can take the lease or the firmware can
fetch an image, it stops leftover driver units, unstages, closes each boot folder without `ended` as exit 137
(`ended-by: reconciliation`), and powers the machine off if it is on. claim-lint:ok: `reconcile` in
`scripts/metal/metal-machine`; 1 of 1 container-restart fault boots in "Measured".

The reaper runs each 15 s, independently of the drivers:

| Condition | What the reaper does |
|---|---|
| A lease whose heartbeat is older than 30 s, or whose holder is gone (unit stopped, crashed or killed) | Ends the boot: ForceOff and poll Off, clear the override, unstage, close SOL, close the record with exit **137** and `ended-by: reaper`, release the lease |
| A lease past its attempt ceiling, whatever its driver reports | The same, exit **124** |
| The machine on with no lease (checked each 60 s), still so 120 s after the first such reading; or on under a lease that has not powered it | ForceOff, and a `stray-power-on` event in `machine.json`. The 120 s cover POST and the boot manager's question, which makes an operator's power-on a persistent session ("Persistent sessions") |
| A persistent session's lease | No attempt ceiling; the reaper ends it like any lease only when its driver's heartbeat stops |
| A quarantined lease | Retries ForceOff each 60 s, adds a second power-off path from the fourth retry, and lifts the quarantine when a read shows the power Off |

**When the lab powers the machine off.** The kernel that starts is never a reason during a persistent session: not one
that somebody chose in the manager's menu, and not one that the manager started because another did not load. The
session goes on, and its `console.log` says `ANOTHER KERNEL STARTS`, which slot and commit came up, and which were
asked for (`otherKernel` in `run.json`). These are all the places that send ForceOff:

| Who | When | Why |
|---|---|---|
| The driver, in a persistent session | `metal-run stop`; `poweroff` in Breenix, after its clean shutdown receipt | Somebody asked for it |
| | The kernel panicked or printed another fatal line, 5 s later | The kernel is dead, and nothing more goes to the disk |
| | No manager start within the POST budget after power-on, no bootable device, or a panic of the manager itself | No kernel starts, and there is no menu to choose from |
| | An error in the driver itself | Nobody watches the machine from then on |
| The driver, in any other boot (a test, an install, an export, a migration, `--run`, or `--verify`) | At its end, whatever the result | The machine was on for that boot alone. One that waited for another kernel ends with both names as its error |
| | At once, when such a boot would start a kernel that it must not: a slot's kernel in place of the test image, another one than the read-only rescue, or the wrong slot of a migration | That kernel writes to the disk that the boot is to leave alone |
| | `--power-cut-after` and the other power-cut tests | The cut is the test |
| The driver, before a boot | The machine is on without a lease | It must start from off. Operations on the disk refuse instead |
| The machine service | The lease's driver is gone, or a bounded boot is past its ceiling (the reaper, above) | Nobody watches it |
| | On without a lease for 120 s, or under a lease that has not powered it | The same |
| | At the service's start, when the machine is on | The same. `metal-deploy --restart` refuses while a lease is held |
| | A quarantined lease, each 60 s | An earlier power-off did not read Off |
| `metal-setup apply` | Before and after the restart that applies BIOS settings | The firmware takes them at power-on |

A restart that does not come back to SSH within 600 s is no reason either: the session says so and goes on.

**When power-off fails** (the driver's, the reaper's or reconciliation's), the lease is quarantined: new boots are
refused (exit 75), and the machine may still be on. The agent that owns the stream reports it. While the container
itself is down, the machine stays as it is until the container returns and reconciliation powers it off first;
the URI answers 404 until a boot stages an image, and the BIOS keeps the machine off after a
power cut. Reaper and startup cleanup restore inventory-on-restart to Disabled after an interrupted setup;
pre-flight checks it before a boot. claim-lint:ok: `Machine.reap` in `scripts/metal/metal-machine`, reaper tests in
`tests/metal_tools_test.py`, and the fault boots in "Measured".

The sampler writes `machine.json`: power state, temperatures and fans from the controller's thermal resource (each
30 s during a boot, each 5 minutes idle, each 60 s while a `watching` file in the store is fresh), the lease's state,
the POST budget, recent machine events, and the power draw as "not reported by this machine".

## The boot record

`/var/lib/breenix-metal/boots/<id>/` (ids are `YYYYMMDDTHHMMSSZ-metal`), in Vigil's folder layout: `run.json`
(platform `metal`, arch `x86_64`, mode, target, payload, `kind` = `boot`, `fault-test`, `console-session` or
`persistent`, the deployed tools' commit, and for a persistent boot its `entry`, `slotAction`, `run` and whether it
was `adopted`), `commit`, `dirty` (0: builds use a clean clone), `console.log`, `serial.txt`, `exit-status`, `ended`; plus
`serial.raw`, `serial.ts`, `events.jsonl`, `delivery.json` (image facts, build facts, baseline, POST and transfer
times), `ended-by`, `claim.json` and `definition/`, for a recovery install boot `disk-write.json`, and for a persistent
install boot `persist.json` (the action, the layout, the slot and the request's size). The service keeps the disk's
record in `disk.json` beside the boot records: before the persistent install the newest verified whole-disk root;
on its layout `layout`, `testRoot` (the test root's last staged image), `slots` (each kernel slot's commit and
installing boot), `install` and `wholeDisk` (the record from before). The persistent kernels' definition files are
kept in `persistent/<commit>/definition/`, and each persistent boot's record gets a copy. `finished.jsonl` lists the closed records with their sequence
numbers, written after `ended` by whichever of the driver, the reaper or reconciliation closed the record, so an
importer that asks for the entries above the lowest sequence it lacks catches up without gaps. Fault tests (`kind: fault-test`)
have no definition and are not scored.

## Physical-disk userspace

Before each main-path boot, `metal_root.stage_root` calls the deployed copy of `scripts/write-boot-target.sh` to write
`/etc/breenix/boot-target` with the requested mode onto a fresh ext2 image, remove a stale suite
sequence, and verify the configuration bytes and selected PID 1 ELF with host debugfs. Metal staging requires
debugfs in the service container and does not launch a fallback container. Deployment carries the current shared
writer, including when the selected kernel predates its default/shell options, and records the writer checksum. Site fields prefixed `GUEST_` become lines in `/etc/breenix/site.env` without that prefix; management
credentials are not guest fields. The staging helper refuses guest field names containing secret-related words.
The delivered image records the resulting component checksums; the cached base root is not edited.

Shell mode starts `/sbin/init shell`; the serial input task feeds its bytes into the console TTY instead of the
kernel debug-command parser. When the prompt arrives, the driver sends `print("metal-console-ok", 6*7)`
through SOL and requires the whole answer line `metal-console-ok 42` after sending it. A suite boot's target declares
`hostkeys host-channel` for the shared host channel (docs/console/contract.md section 10): the driver answers each `SUITE <id> HOSTKEY` record
once by typing a `BXKEY <report>,...` line per chord through SOL, HID boot keyboard reports that the kernel replays
through its USB boot keyboard's interrupt-IN completion path, and records what it sent as `hostkeys` events. While
that path is armed the kernel reads serial input as host-key lines only. Suite mode copies the commit's
manifest and verdict tool into the boot record, waits for that suite's `SUITE_SEQUENCE READY` line (it follows the
suite's DONE and its memory record, docs/suites/README.md, "Memory record"), and confirms power-off before
running the manifest verdict against the captured serial. The scorer runs as a transient unprivileged user with
management files hidden, no network, a clean environment, a 20-second runtime limit and a 25-second caller timeout. A DONE with failed, missing, out-of-order or skipped cases fails the boot, and so does a memory record with `reclaimed=FAIL`. Shell has a
180-second handoff deadline; suite mode uses the 420-second suite deadline and a further 900-second absolute budget
for firmware and delivery (a 1320-second attempt ceiling).

For a diagnostic case watch, `metal-run boot --suite ID --case CATEGORY[/CASE]` passes the existing suite
selector through the per-boot intent. It keeps the production build and host-key route. The capture records
`watch=true`, `onlyCase`, and `evidenceEligible=false`; it is not full-suite acceptance evidence. The selector
accepts one case or category, and its final panel idles. Stop the owned boot with `metal-run stop ID` after the
required case and diagnostic records have arrived. Filtered watches do not start the suite-sequence resume
collector or write milestone verdicts. The suite and its runner are unchanged by this host option.
Native suite boots, including category and case watches, start the machine service
that supervises `metal-http`. Before power-on the driver checks the staged native
upload route with a non-consuming HEAD request. A stale HTTP handler refuses the
boot with a request to deploy tools with `--restart`. The sequence resume collector
does not serve native uploads; it remains disabled for filtered watches.

Any main-path suite runs this way (`metal-run boot --mode suite --suite ID`). Its fixtures are the ones the other
launchers attach: the ext2 root on the physical disk, and the machine's own network port with its DHCP lease where
QEMU attaches a user network. The Developer SDK suite also needs its host side: `metal-run` passes the suite to the
build, and `metal-build` runs the commit's SDK suite host harness for x86-64 on a copy of the root under the same
build lease, so the delivered root carries the SDK's records (`suite` in `build.json`; the driver refuses a
build staged for another suite). A manifest's `diskChecks` (files-io's raw writeback checks) require a cold firmware
read of the physical disk, before any filesystem mount. After the suite boot
powers off, the driver retains its lease and starts a separate cold-readback boot
record with the same built firmware. The lease transfers directly to that record,
so a queued disk user cannot intervene. A manual retry can use
`metal-run boot --payload disk-readback --source-boot ID --branch BRANCH --sha SOURCE_COMMIT`; it builds
only the deployed firmware stub under a metal-build slot. The readback identifies the disk by its
exact storage record, and uploads its raw sectors to a one-use, lease-bound HTTP
route. No kernel or filesystem is loaded on that boot. An intervening disk-root
boot invalidates the association, including when it reuses the same build.
The source suite remains failed pending this evidence. The retained manifest
scorer receives `--disk` only after the complete upload, size, root record and
digest have been verified and the readback boot has powered off. It checks the
original byte expectations without guest page-cache reads. The driver also waits
for the measured kernel stages before accepting the mode result. The console-gap and fatal-output vetoes apply (issue #1702).

<!-- claim-lint:ok: `all` is the flag's name; scripts/suite-sequence.py (resolve) and scripts/metal/metal-boot implement this paragraph. -->
A suite boot can run several suites in turn for one boot's firmware, delivery and build time:
`metal-run boot --mode suite --suite directories,memory,files-io`, or `--suite all` for the main-path effort suites
eligible under docs/suites/README.md, "Several suites in one boot".
The native card permits a named `--suite gpu` for admission diagnostics and category development.
Until native CAPS reports `ADMITTED` at milestone 8.7, `suite-sequence.py` explicitly leaves `gpu` out
of x86-metal's aggregate selection and prints that admission reason with the named-suite command.
`metal-run` resolves the list against the commit's own `docs/efforts/path.json` and manifests with the deployed
`suite-sequence.py`, and refuses a list that puts `console` anywhere but first or `files-io` anywhere but last.
Staging writes the list beside the boot target and checks that each suite's binary is on the root; the build stages
the SDK suite's host side when the list includes it. The final marker is `SUITE_SEQUENCE DONE`; each suite has the
420-second deadline from its own START, and the attempt ceiling grows by 420 seconds per further suite. After
power-off, whether or not the sequence finished, the commit's `scripts/suite-sequence.py score` scores each suite
from its own part of the serial into `suite-verdict.txt`, one line per suite (PASS, FAIL, STALLED with its reported
cases, NOT-RUN or NOT-ISOLATED). `run.json` lists the suites in `suites`, and keeps `suite` for a boot of one.

## Tests mode

`metal-run boot --mode tests` measures the main path's boot-path milestones (`docs/boot-path.json`) on this machine
the way the ARM64 targets measure them: from the testing kernel's own boot. `metal-run` passes `--features testing` to
the build, and `metal-build` builds the kernel exactly as `run.sh --tests` does for its targets (`cargo build --release
--bin qemu-uefi --features testing`; `profile` `testing` in `build.json`). The x86-64 testing kernel reads its test
binaries from a BXTEST disk, which the QEMU launchers attach as a second drive; this machine has one hardware disk,
which holds the root. So the build also delivers the userspace build's `target/test_binaries.img` (`testBinaries` in
`build.json`), and the driver hands it to the kernel as the bootloader's RAM disk in place of the boot intent; on
the persistent layout the RAM disk is a format-2 intent naming the test root, padded to 4 KiB, with the BXTEST image
after it (`tests 4096 <bytes>`). The kernel takes a RAM disk that starts with the BXTEST header, or the image the
intent's `tests` item points at, as its test disk and not as a root
(`kernel/src/block/ramdisk.rs`), so the root is the physical disk, installed for this boot as in the default, shell, probe,
suite and console modes; staging writes it as a default boot's root; the testing kernel has production init compiled out, so it does not read
that boot target (`kernel/src/main.rs`).

The boot ends at the testing kernel's last report line, `USERSPACE TEST REPORT DONE`, or at the first `fatal` pattern
of the commit's `docs/boot-path.json`, as `scripts/wait-boot-done.py` ends a Parallels or VMware testing boot. Completion first validates the test-binary loader totals, rejects skips and failed canonical programs, and checks
process exits against the existing exit contracts with complete publication accounting. The shared validator is
`scripts/test-report-verdict.py`; the build record includes it, the canonical test list, and the exit classifier's
contracts from the boot commit. `milestone-verdict.json` records its result under `testReport`; a failed or incomplete
report makes the boot fall short even when its milestone markers are present. It waits for no metal-path stage: after power-off,
`milestone-verdict.json` scores each milestone of the boot's own copy of `docs/boot-path.json` (`definition` names
it) by its `x86_64` stage list against `xtask/src/boot_stages.rs`'s markers, a stage reached when one of its marker's
alternatives appears on a serial line other than the test runner's announcements, and lists each milestone's
`missing` stages. A milestone with a missing stage makes the boot fall short (exit 1). `run.json` records mode `tests`.

## The disks

Embedded SATA stays enabled in **AHCI mode**, not RAID. The stream owns the disk; `metal-storage` is scheduled
after `metal-userspace`, in parallel with `metal-network`, to implement SATA/AHCI and the Breenix filesystem on it.
The bootloader arrives over HTTP; the root for main-path boots lives on the
physical disk. Before the persistent install the root is the whole disk: the
firmware delivery stub selects the previously owned disk by its complete storage
record, installs a fresh userspace image, flushes and reads its bytes back, and
writes the new root record last. On the persistent layout ("Boot manager and
persistent install") the same steps write the test root partition, named by its
unique GUID, and the record is that partition's first sector. The kernel then
mounts the root its boot intent names. Other partitions and discovered disks keep
their write refusal. Recovery fault boots retain a RAM-disk root.

Each test-root boot reinstalls its staged root, including on mode and suite
switches. No mutable ext2 state crosses boots: consumed fixtures and
fixed-path writeback outputs from an earlier run cannot satisfy the next run.
The build digest records the base image and private configuration for provenance;
it does not authorize reuse. Firmware verifies the installed bytes before kernel
entry, and the driver persists the new disk record on `suite fixture verified`,
so a kernel panic before mount does not lose disk ownership. Kernel mount still
has to report the exact record before a boot can pass.

Private reconnaissance, site identifiers, addresses, credentials and service tags
stay out of this repository and public evidence.

### The SATA controller

The AHCI driver takes its completions by MSI through the local APIC whenever the APIC is active, the FADT allows
MSI and the controller has an MSI capability (PCI Local Bus 3.0, 6.8.1; `kernel/src/arch_impl/x86_64/msi.rs`).
This needs no knowledge of how the firmware wires INTx, which on this machine is unknown (the controller's
Interrupt Line reads 0xFF). Without MSI the driver keeps its earlier rule: INTx on line 10 or 11 where that routing
is known (QEMU), and no attach otherwise. On x86 the driver then reports each SATA drive's size from IDENTIFY
DEVICE and reads its first 34 sectors (the protective MBR, the GPT header and its entries), saying whether the
completion arrived by MSI, which kind of partition table is present, and whether a Breenix storage record is.
It prints neither the sectors' bytes nor the drive's model or serial number. Writes are native multi-sector
commands of up to 128 sectors (64 KiB), as reads already were.

### Writing the disk: install and disk-root boots

The kernel lifts its write refusal for the installed root disk, identified by a
storage record in a disk's first sector (`kernel/src/block/install.rs`). ext2 leaves its first 1024 bytes unused,
so the record has that sector to itself. A record is the line `BREENIX-STORAGE 1`, one record line, and NUL
padding to the end of the sector.

- **Install boot** (`metal-run boot --mode probe --disk install`). Staging writes `install-root <boot id>` into
  the RAM-disk image's first sector (`metal_root.write_install_record`, which refuses an image whose first sector
  is not empty) and records in `disk-write.json` what the kernel will write: the image's size, LBA 0, the SHA-256
  of the image after its first sector, and the SHA-256 of the root record that will precede it. Before root
  mounts, while the RAM disk is still as delivered, the kernel finds the request, refuses unless exactly one
  hardware disk is attached and it is at least as large, grants hardware writes, copies sectors 1 onwards, writes
  `root <boot id> <bytes> <sha256>` into sector 0 last and flushes, then revokes the grant. An interrupted copy
  therefore leaves no root record. It then reads the copied sectors back, compares them with the RAM disk and the record,
  and prints `[storage] read back identical: <bytes> bytes, sha256 after the record sector <hex>`. The driver
  compares that line with `disk-write.json` (event `disk-write-verified`) and, when they agree, records the disk's
  contents in the service's `disk.json`. Root then mounts from the RAM disk, the hardware disks are read-only
  again, and the `ramdisk-root` milestone's stages print as on any RAM-disk boot.
- **Disk-root boot** (`metal-run boot --mode probe --disk root`). The image carries no RAM-disk root (console boots carry a small intent payload, checked as event `console-intent`); the driver
  refuses to start one when `disk.json` records no verified install. The kernel reads the first sector of each
  attached hardware disk, needs exactly one root record, reports it, says whether the image after the record still has the
  recorded SHA-256 (true on the first boot after an install; later boots write the root, so this is a report, not a
  refusal), grants writes for that disk, and mounts it as root. Init and the probe run from the disk; the probe's
  ext2 file and directory round trips are its writes. The driver checks the reported record against `disk.json`
  (event `disk-root-record`).

Each boot shape lacks a milestone the other produces: an install's root is the RAM disk, and a disk-root boot has no
RAM-disk root. The driver therefore does not wait for `disk-filesystem` on an install boot, for `disk-io` or
`ramdisk-root` on a disk-root boot, or for either storage milestone on a probe boot without `--disk`
(`bootShapes` in `docs/metal/boot-path.json`, used by the driver and retained scorer).

## Boot manager and persistent install

The machine keeps a persistent Breenix install on its disk and still runs the unattended test loop. A Breenix boot
manager on the disk's EFI system partition starts first, asks the boot host whether the lab has a test boot pending,
and then either starts the network test path or boots the persistent install. A test boot rewrites only the test
root partition. The persistent system is a writable BreenFS root with one installed OS. Live changes go directly
into its normal paths. The default flash replaces the kernel in the EFI system partition. The explicit `--replace-usr`
flash replaces `/usr` on the system partition.

### Disk layout

The disk carries a GUID partition table (UEFI 2.10, section 5.3): the protective MBR in LBA 0, the primary header in
LBA 1, 128 entries of 128 bytes in LBA 2-33, and the backup entries and header in the disk's last 33 sectors. Each
partition starts on a 1 MiB boundary.

| # | Partition | Type GUID | Size | Holds | Written by |
|---|---|---|---|---|---|
| 1 | EFI system partition | `C12A7328-F81F-11D2-BA4B-00A0C93EC93B` | 2 GiB, FAT32 | `\EFI\BREENIX\BOOTMGR.EFI`, `PAIR-<SHA256>.EFI` for paired managers, `MANAGER.CFG`, `A\SLOTS.REC` and `B\SLOTS.REC`, their kernel images, and `\EFI\BOOT\BOOTX64.EFI` for the removable-media path | the install's delivery stub and the manager |
| 2 | Breenix test root | `DAC951C3-27DF-4E3D-8B9E-487906AC2C81` | 4 GiB, ext2 | the root test boots get | the delivery stub, before each test boot |
| 3 | Breenix system | `2EF14A34-ABBD-48F8-83D6-F2A8C7B4A9FE` | 8 GiB, ext2 | the persistent install's root: userland, `/etc`, `/root` | persistent boots; the install boot's migration |
| 4 | Breenix home | `9BFEAEF9-4F51-45DE-8BCF-5CEC1603B862` | 16 GiB, ext2 | `/home` of the persistent install | persistent boots |
| 5 | BreenFS system | `FAD521D2-3783-43CC-BE73-60ED528454C9` | 64 GiB, breenfs | migrated system and shared state | add-breenfs request; subsequent persistent boots |
| 6 | BreenFS home | `F93914AD-57E7-4FEB-A52E-295A07FD7E35` | 256 GiB, breenfs | migrated home | add-breenfs request; subsequent persistent boots |

Layout v1 has entries 1–4. Layout v2 adds entries 5–6 without changing the first four. Layout v3 clears entries
3 and 4. The remaining partitions keep their entry numbers, GUIDs and ranges. The disk GUID and unique partition
GUIDs are random. The boot host
makes them for the one-time install and keeps them in the service's `disk.json` (`layout`), with each partition's
first and last LBA. The Breenix type GUIDs above are constants of this layout and name a partition's role;
the unique GUIDs name one disk's partitions.

A kernel slot is a boot disk in the delivery stub's format ("Delivery"): a GPT disk image with one FAT partition
holding the pinned bootloader, `kernel-x86_64`, `boot.json` and a `ramdisk` that carries the slot's boot intent.
The bootloader loads its files from the root of the volume it was itself loaded from, so two kernels cannot share one
FAT volume; each slot is a whole boot disk that the manager attaches as a RAM disk, exactly as the stub attaches the
disk appended to it. New images have names of the form `K0000001.IMG`, drawn from a rising sequence. The installer
or manager writes each new image to a fresh file and flushes it before publishing a reference. Each 4096-byte
`SLOTS.REC` holds its sequence, the raw live-flash attempt manifest (up to 512 bytes), and the names, sizes,
SHA-256 digests and original note bytes of CURRENT, PREVIOUS and the trial or staged installer image. A digest
covers the record body. Older installations may have `CURRENT.IMG` and `PREVIOUS.IMG` referenced by their original
names after import.

### The boot manager

`metal-boot-manager` is the second binary of `scripts/metal/efi-stub`: the same toolchain and the same rule (written
only from the UEFI and PE/COFF specifications), sharing the stub's UEFI declarations and its boot-disk attach code.
The one-time install copies it to `\EFI\BREENIX\BOOTMGR.EFI`, adds the load option `Breenix boot manager` for it
(`Boot####`, UEFI 2.10, section 3.1.3), and writes `BootOrder` so it is first, the firmware's HTTP boot option second
and the other options after them in their earlier order (section 3.1.2). The install writes these variables from the
machine itself through the runtime variable service; the management controller is not asked to change the boot
order. When the manager cannot be loaded, or returns, the firmware goes on to the HTTP boot option, so a broken
manager leaves the test loop working.

**The manager starts the kernel that was flashed last.** The lab can ask for something else, which is a test boot, the
previous slot, or the rescue. Nothing else keeps that kernel from its start: not a network without an address, not a
lab that is down or busy, and not a test boot that does not load. No older kernel is started by itself. The previous
one stays in the menu, and a network recovery works as before.

On start the manager:

1. Writes `breenix-manager: started: firmware <vendor> revision <n>` to COM1 and reads `MANAGER.CFG` and the slot
   records from its own volume. It verifies named images by size and SHA-256, trying CURRENT and PREVIOUS in the
   newest valid record and then in the older record if their loaders fail. Missing configuration uses the same
   boot order before returning to firmware with the watchdog armed. Network probe
   mode requires a URI in the image's own device path. `MANAGER.CFG` holds `query <url>` (the lab's question), `countdown <seconds>`,
   `test-path load-file`, and two lines the install's stub adds: `port <hex>` (the device path the firmware's HTTP
   boot loaded the stub from: the network port, its address and the boot URL) and `http-option <hex>` (the HTTP boot
   option's number, the stub's `BootCurrent`). These are site values; the manager does not print them.
2. Draws the menu on the firmware's graphics output, with the status line `Asking the lab whether a test boot is
   pending`, and writes the same rows to COM1 (`breenix-manager: menu: ...`).
3. Joins its port to the switch's group ("A grouped port", below), and then asks the boot host: DHCP on that network port (the DHCPv4 protocol, section 29.2), then an HTTP `GET` of
   the query URL (the HTTP protocol, section 29.6). DHCP is bounded by three DISCOVER tries (2, 3 and 4 s) and two
   REQUEST tries (2 s each), and each HTTP exchange by 4 s, so a boot host that is down or does not answer costs at
   most about 21 s, after which the manager goes on to the persistent install.
4. Acts on the answer and shows which answer it acted on, on the screen and on COM1
   (`breenix-manager: lab answered: ...`).

The standard menu offers **Breenix** (the current slot, the default), **Breenix (previous kernel)** (marked
unavailable until the record names a PREVIOUS image), **Test loop (network)** and **Firmware setup**. The up and down arrow keys move the
selection, Enter starts it, and a countdown of 5 seconds starts the default; any key stops the countdown. Keys come
from the firmware's console input, which joins the USB keyboard and the serial console redirection.
On the migrated layout, the BreenFS upgrade also enables **Breenix (read-only ext2 rescue)** while the
rescue image and both configured ext2 partition GUIDs are present.

| The lab answered | The manager |
|---|---|
| `test <boot>` | Shows `Test boot requested by the lab (boot <boot>)` and starts the test loop after 3 seconds (`Starting the test loop in 3 s; a key does not cancel it.`). A key pressed meanwhile does not cancel it: the screen says `The lab's lease holds this machine for boot <boot>; the test boot goes ahead`. |
| `persistent <boot> <current or previous> [commit or rollback]` | A persistent session holds the lease. It applies the slot action (below), then counts down to the named entry; a key stops the countdown and the operator chooses. For `current` without an action it starts the newest kernel, as it does without an answer. When the action fails, it does so too. |
| `persistent <boot> rescue` | A bounded verification lease selects the read-only ext2 rescue without a slot action. When the rescue is unavailable, the manager says so and starts the newest kernel. |
| `busy <boot>` | The lease is held by a boot that has not powered the machine on yet; the lab may power it off. The manager says so and starts the newest kernel. |
| no answer (DHCP or HTTP failed, or a reply it cannot read) | Says `The lab did not answer (<why>)` and starts the newest kernel: a staged one that was not taken yet at once ("Slot actions"), or else **Breenix** after the countdown. |

Starting an entry:

- **Breenix** and **Breenix (previous kernel)** read the slot's image into memory, attach it as a RAM disk the way
  the stub attaches its disk, let the firmware's partition and FAT drivers bind to it, and start
  `\EFI\BOOT\BOOTX64.EFI` from it: `breenix-manager: booting current <commit>`. Just before, the manager leaves the switch's group and reads
  its screen back once more and reports it, so a console capture that began late still holds the menu.
- **Test loop (network)** starts the firmware's HTTP boot (`breenix-manager: starting the test loop`). This
  firmware's boot options are vendor device paths without a URI node, so the manager loads the boot image through
  the port instead: `LoadImage` with `BootPolicy` set, as a boot manager loads a load-file device (sections 3.1.2
  and 24.7), of the recorded path when a load-file handle covers it, otherwise of the port's own HTTP boot child
  with its URI node replaced by the recorded one (or the recorded one added). When the firmware has no such handle,
  or refuses the load, the manager sets `BootNext`
  to the HTTP boot option and resets, and the firmware boots that option as its own (one more POST). Either way the
  firmware fetches the boot URL itself, as under the one-time `UefiHttp` override; the manager prints which path it
  took. On a grouped port the manager fetches the image itself ("A grouped port"). A test loop that does not start
  gives way to the newest kernel.
- **Firmware setup** sets `EFI_OS_INDICATIONS_BOOT_TO_FW_UI` in `OsIndications` and resets, when
  `OsIndicationsSupported` offers it (section 8.5.4). This machine's firmware does not offer it and has no setup
  load option, so the entry reads `Firmware setup (restarts; press F2 at the firmware logo)` and restarts the
  machine for the firmware's own setup key.

A failure returns to the menu with its reason. What the countdown started and could not start gives way to
**Breenix**, after another countdown. What an operator chose waits for the next choice.

**A grouped port.** A switch that groups the machine's ports by LACP passes nothing on a port until the other end
speaks the protocol, so DHCP alone finds no network there. The manager speaks it on its one port, with the kernel's
own protocol code (`kernel/src/net/lacp.rs`, IEEE 802.1AX-2008 section 5.4): active, with the short timeout, and with
the port's address as its system. `manager/link.rs` sends and takes the frames through the firmware's managed network
(UEFI 2.10 section 25.1), from a timer, so the partner hears from it while DHCP, HTTP, or a fetched image has the
processor. `group.rs` says when to go on. DHCP begins:

- when the port is in sync, and frames go both ways: `lacp: in a group after <n> ms`, in about 2.5 s;
- after 3 s with a link and without a word from the other end, which is then a plain port: `lacp: a plain port`;
- after 9 s in any case, for a link that comes late or a partner that does not agree.

`lacp: <n> messages left, <n> came (<status>)` stands before that, with the last error of the firmware.

The firmware itself does not speak LACP. On a grouped port its HTTP boot has no network after a reset, so there the
manager fetches the boot image and starts it from memory. The image finds the port, its address, and the boot URL in
its device path, as after the firmware's own HTTP boot. The whole fetch has 120 s, the address included. A boot
host that is slower than that, even one that always gives a little more, has lost its request, and the newest
kernel starts, long before the watchdog's 300 s would restart the machine and have the lab asked again. On a plain
port the firmware fetches by its own limits, and there the watchdog is the last one. The manager stays in the group while that image runs, until
the image ends the firmware's services. From then on the kernel speaks for the port, if it groups it.

**Who is trusted.** The boot host and its network are trusted: no answer of the lab is signed, so whoever can forge
packets on that network can answer as the boot host, and can have the machine start an image of theirs.

If the firmware does not give back the manager's LACP child before a kernel starts, the manager says so and leaves
that child's memory allocated. The firmware's drivers end with its boot services.

**Slot actions.** `commit` selects the staged installer image as CURRENT and makes the old CURRENT PREVIOUS.
`rollback` swaps CURRENT and PREVIOUS. A live flash takes no action of the lab: the manager checks the staged image,
writes it to the ESP, and makes it CURRENT in the same record that notes the attempt, before it starts it. So each
later start finds it there, and takes it no second time. `live flash: trial <token> <commit>` and
`live flash: promoted <token> <commit>` say so, and the second line comes again at each start from that image. A trial
that an older manager left unconfirmed becomes CURRENT at the first start of this one. A flash that was made for
another CURRENT (`stale base`), or that does not pass its checks (`live flash refused`), stays where it is, and
CURRENT starts.

PREVIOUS is the kernel that ran when the new one was flashed. Usually that is the old CURRENT. When the machine runs
PREVIOUS, because CURRENT is bad, the flash says so with one more line in its manifest, `running <SHA-256 of that
slot's note>`. PREVIOUS then stays, and the bad kernel gives way. So several bad flashes in a row leave the kernel
that they were made from. Without that line (CURRENT runs, the running kernel is in neither slot, or the record is
an older one) the old CURRENT becomes PREVIOUS. `disk.json` follows the same rule, and the line goes only to a
manager that it records with manifest version 3. The slot record on the ESP keeps the manifest without that line, so
an earlier manager, which the firmware still offers, reads the record too.

Version 1 manifests name a kernel alone. Version 2 also
requires the named BreenFS root to exist with flags 0 and the candidate's `ramdisk` to name that same userland.

The manager publishes each transition by overwriting the older record from the beginning and flushing it. The two
records sit in separate directories. Startup ignores a record with a bad digest. Cleanup retires generated and
imported images once neither valid record names them, and removes the retired legacy notes. A failed or
interrupted image write can leave a higher sequence on disk. Cleanup frees its image data and keeps the highest
unpublished filename empty so the next transition skips that sequence. The slots stay as they are if the
ESP runs out of space during the write.

On first start, the manager checks and finishes a recoverable legacy `SLOT.TXN` and imports the existing slots by
name. If legacy recovery detects a torn rename, it tries the first boot-shaped legacy image in CURRENT, PREVIOUS,
NEXT, SWAP, TRY order, without modifying the ESP. The serial line `slot recovery failed; booting <name> read-only`
identifies this path. The recovery installer repairs the ESP separately.

The manager still prints `breenix-manager: slot commit: current <commit>, previous <commit>` or
`slot rollback: ...`, with `previous empty` when applicable. The driver records those lines in `disk.json`
and consumes the observed lease action before subsequent queries. `booting current|previous <commit>` identifies
the selected run's commit and saved definition. A commit with no staged image leaves the slot records as they are.

**The screen.** The manager draws its own text with the console font the kernel's screen console uses
(`libs/console-font`, size 20, regular), in white and black, through the graphics output protocol's `Blt`
(section 12.9), then
reads the screen back with `Blt` and compares each glyph cell with the font's pixels for the character drawn there:
`breenix-manager: screen read back identical: <rows> rows, <cells> glyph cells match the font` (or the count that
differ), and `breenix-manager: row: <text>` for each non-blank row, as `/proc/fbcon/check` reports the kernel
console. A machine without graphics output gets the menu on COM1 only.

**Probe mode.** Started over the network (its image's device path is not a file on a disk), the manager draws the
menu, asks the lab, and reports what the firmware offers it (the load options' kinds, the network port's DHCP
binding, the HTTP boot option's load-file protocol), then prints `breenix-manager: probe complete` and halts. It
writes no disk and no variable. `metal-run boot --payload manager` serves it this way; this is how the manager is
tried on the machine before it is installed.

### The lab's answer

The image server answers `GET <directory of the boot URL>/manager` from the lease and the queue, with one text
line. The query is logged as `manager-query` with the answer, and the driver of the boot holding the lease records
it as an event; it is not the firmware's image request, so it neither starts nor ends the POST measurement.

| Lease | Answer |
|---|---|
| A boot of any kind except a persistent session, powered on | `test <boot>` |
| A persistent session, powered on | `persistent <boot> <entry> [commit or rollback]` |
| Claimed but not yet powered on, or quarantined | `busy <boot>` |
| No lease | `persistent <new boot> current`: the server takes the lease for a new persistent session (an operator who powered the machine on at the machine) and starts its driver |

### Boot intents and root selection

The kernel's root and home come from the boot intent, the `ramdisk` file of the boot disk (the stub's or a slot's).
Format 2 is a header line and one line per item:

```text
BREENIX-BOOT 2
target <target line, as in /etc/breenix/boot-target>
root <unique partition GUID>
home <unique partition GUID>
tests <offset> <bytes>
```

`home` and `tests` are optional. On a physical boot without a RAM-disk root the kernel reads the GPT of each
attached hardware disk, checking the header and entry CRCs, and mounts exactly the partitions the intent names:
exactly one partition on the attached disks must have the root's unique GUID, and its type must be the test-root or
the system type. The home must pair with the root as the table below gives (the system partition beside a test
root, the home partition beside the system root) and must not be the root itself. Any other result is a loud
failure (`[storage] root refused: ...` or `[storage] home refused: ...`) and the boot has no root or no home; the
kernel does not look for a root anywhere else. It reports what it chose: `[storage] root partition: <test root or
system> <GUID> LBA <first>-<last> on <disk>` and `[storage] home partition: ...`. A format-1 intent (`BREENIX-BOOT
1`, a target line only) selects the target and names no partition, and a format-2 intent that does not parse is
refused rather than taken for a RAM-disk root (`[boot] boot intent refused: ...`).

| Boot | `root` | `home` |
|---|---|---|
| A test boot (default, shell, probe, suite, console, tests modes) | the test root | (not given) |
| The install boot's migration (`target persistent-install`) | the test root, holding the new userland | the system partition |
| A persistent boot (`target persistent`) | the system partition | the home partition |

Test boots are given only the test root's GUID. The `persistent` target is the default boot (the
services, sshd, the boot script and getty on the six virtual terminals) with the USB keyboard replug exercise, so a
persistent boot measures `usb-keyboard` in full the first time the operator types. A tests boot's `tests` item gives
the offset and length of the BXTEST image that follows the intent in the same RAM disk; the testing kernel takes that
image as its test disk.

Format 3 uses `BREENIX-BOOT 3` and the format 2 items other than `root` and `home`,
plus one to six `mount <guid> <path> ro|rw` lines. Exactly one path is `/`, paths are
unique absolute strings of at most 64 bytes using lowercase ASCII letters, digits, `/`,
`.`, `_` and `-`, with no `.` or `..` components. At most two mounts are writable.
The complete intent is at most 1024 bytes. Malformed format 3 intents are refused.
The migration, cutover and rescue boot intents use format 3. Writable mounts name
the BreenFS system or home volumes.

For the disposable ARM64 VM migration cycle, put a nonempty `migration.txt`
in the operator's ext2 home before staging `migrate`. After cutover, rescue and
return each reach SSH readiness, run the probe from another terminal before
requesting guest poweroff. Supply the operator's private identity and the
trusted guest Ed25519 public host key. The probe uses the operator configured
in the private VM site file (`BREENIX_VM_SITE`).

```sh
scripts/vm-persistent.sh qemu probe-migration --run-dir "$run" \
  --identity "$operator_key" --host-key "$guest_host_public_key"
```

The probe checks the generation marker and `/proc/mounts` through strict SSH,
then compares the SSH readback of `migration.txt` byte for byte with the frozen
ext2 home image. The scorer requires that boot's receipt and authenticated
guest poweroff before passing cutover, rescue or return.

### The write fence

Physical boots keep hardware disks read-only until the roots are chosen. Then the block layer allows writes to the
chosen partitions' LBA ranges only: the AHCI, NVMe and VirtIO write paths refuse a write unless its first and last
sector lie inside one of them, whichever path asks for it, and count and report the first eight refusals (`[block]
write refused by the fence: ...`). The fence names one disk and at most two ranges, is set as root and home are
chosen, and is sealed once they are mounted: `[block] write fence: <disk> LBA <first>-<last>[, <first>-<last>]`.
On that disk, a partition whose node root opens for writing joins them until the node is closed. The open is refused
(EBUSY) if any of its sectors are mounted, are in a swap area, or belong to a partition of the persistent install,
mounted or not, so this reaches the EFI system partition and the test root, and not the installed system or its home
(`kernel/src/fs/devfs/disk_file.rs`). To `mount` and `swapon` these partitions stay read-only, and so do
other hardware disks to everything.
Root can open the whole disk for writing, too, to change its table. The open adds nothing to the fence. Each write
adds the sectors that it touches while it lasts, and is refused (EBUSY) before that if one of them is in a partition that is
mounted, is swap, is open with `O_EXCL`, or belonged to the persistent install at the open
([a disk and its partitions](../devices/partitions.md)).
Otherwise, whole-disk writes (the partition table, the load option) exist only in the stub's install
mode, before any kernel runs. The kernel's own recovery install (`--disk install`) copies its RAM disk into the test
root partition, not onto the whole disk.

The fault-test feature `block_fence_inject`, compiled only into a fault-test kernel (`metal-run boot --inject
fence-out-of-partition`), reads the sector just below the root partition and the one just above it and writes each
back unchanged through the raw disk device, then does the same inside the partition (its second sector, which ext2
leaves unused). The boot passes with `[fence-fault] PASS: below=refused above=refused inside=written`. A production
kernel is built without the feature, so it has no fence-fault code, and the driver refuses a fence fault boot whose build is not the fault-test kernel.

### Test boots on the persistent layout

Once `disk.json` records the persistent layout, the driver powers the machine on without the one-time `UefiHttp`
override: the firmware starts the manager, the lab answers `test <boot>`, and the manager starts the HTTP boot option,
which fetches the boot URL as before. The stub's suite-disk request (format 2) names the test root by its unique GUID;
the stub writes the image through that partition's own Block I/O, so its writes cannot leave the partition, with the
storage record in the partition's first sector written last, as before. A cold disk readback reads the test root
partition. A tests boot's RAM disk is its intent followed by the BXTEST image.
The kernel opens its write fence for the test root's LBA range. The watchdog fault kernel uses a RAM disk
and stages no disk partition. Under DEV-387, the manager may recover into writable CURRENT after the controller resets
the machine on a version-3 BreenFS layout with a closed migration. Preflight refuses the fault before power
on older layouts and while migration is open. The verdict requires the recovered kernel's
`[fs] root mounted from the system partition` line on BreenFS.

Filesystem suite boots append the ARM64 QEMU fixture images to the staged root image. The root record
keeps the root image's own length. The format-2 intent records each partition-relative range as
`fixture <byte offset> <byte length> <role>`. The four 64 MiB slices follow the root contiguously in
ARM64 discovery order: `read`, `corrupt-node`, `corrupt-data`, `scratch`. The host checks the staged
length against the recorded test partition. The kernel checks the slices against the root record and
the partition's actual GPT bounds before exposing them as additional `/dev/disk<N>` devices. Only
the read fixture has a read-only device wrapper.

Cold readback streams the staged range through the same partition handle after confirming the source
boot's root record. The scorer receives the root prefix at its original length and the scratch slice
from that upload as its companion image.

### Persistent partition export

`metal-run export-persistent --branch BRANCH` queues a firmware boot for the cold copy of the last install's
system and home partitions. The delivery stub checks their GPT GUIDs and ranges against the install record,
checks that they share a disk with the recorded test root, and reads them through UEFI Block I/O. It sends each
image in consecutive parts of at most 1 GiB over the cold-readback HTTP transport and reports the byte count
and SHA-256 of each part and the whole partition over SOL.

The boot driver immediately requests ForceOff when the boot manager reports an answer other than
`test <id>` for this boot, starts a countdown to a persistent entry, reports that its installed configuration
is unavailable, or announces a boot from the current or previous persistent slot. The same check applies to
ordinary test boots, and the driver records the trigger and power-off result under `bootManagerAbort` in `run.json`.

After confirmed power-off, the driver compares firmware and host measurements for the parts and whole images.
When they match, it publishes the two images in the private store at
`/var/lib/breenix-metal/persistent-exports/<id>/`. It records the GUIDs, inclusive LBA ranges, byte counts and
digests under `persistentExport` in `run.json`, with the index, byte offset, count and digest of each part.

### BreenFS migration acceptance

After the E24 coordinator opens acceptance, deploy the reviewed tools with `metal-deploy --restart`
under the branch-tools lock. Pass the reviewed branch and commit as
`--branch BRANCH --sha SHA` to each command. Follow each returned boot ID to successful
completion before starting the next command.

| Command | Evidence |
|---|---|
| `metal-run install-persistent --add-breenfs` | Firmware writes and reads back GPT entries 5 and 6 and their images. |
| `metal-run migrate-persistent migrate` | The test root and the ext2 sources mount read-only. The migrator checks its two manifests and records their SHA-256 digests. |
| `metal-run migrate-persistent readback` | Firmware uploads both BreenFS rings and the current allocation set. The host reconstructs sparse images and runs `breenfs-check --full` on both. It verifies the original 24.16 copy-off and the intervening boot records, then compares independent host manifests with both guest digests. |
| `metal-run migrate-persistent cutover` | With matching manifests recorded, firmware stages the read-only ext2 rescue and the BreenFS candidate. The candidate boots from the test path and verifies over authenticated SSH before promotion. |
| `metal-run migrate-persistent rescue` | The boot manager promotes the verified candidate and selects the previous, read-only ext2 rescue slot for this boot. SSH verifies the generation, mounts and home access. |
| `metal-run migrate-persistent return` | The manager boots the promoted BreenFS slot and SSH verifies its generation, mounts and home access. |

The final run stores `filesystem-persistent-root.json`. Each successful phase records confirmed
power-off. The idle boot manager selects the test path even after the cycle closes. After a
successful return, the cycle releases the gate on explicitly leased persistent boots.

Keep the reviewed tools deployed through acceptance. Preserve a failed phase's records and get
the coordinator's ruling before retrying it. The next attempt checks the failed boot's manager
route and confirmed power-off, or that the attempt ended before power-on. Retrying add uses the
same layout and can initialize the same two BreenFS volumes again before migration. Retrying
rescue after confirmed promotion boots the previous slot without another slot action. Stop
for recovery if the GPT copies or slot records disagree, migrated data is partially written, or
the phase reports a manifest mismatch.

For 24.19 acceptance, use `metal-run close-migration RETURN_BOOT` while the lease and
queue are empty and the machine is off. It binds closure to the completed 24.18 return
record and preserves the idle test answer. Normal `install-persistent` on layout v2
requires that closure. Its install boots use the disposable test root read-only,
mount only the BreenFS system and home volumes writable, and save the ext2 rescue
pair for the manager's separate rescue entry before the first promotion replaces PREVIOUS.
An authorized `metal-run boot --persistent --entry rescue --verify` selects that slot
under a lease. A rescue selection after return prevents reclaim.
The installer snapshots home
read-only and publishes the new system root by renaming its completed draft. The S21
SSH probe checks the selected generation, shared mounts and readable BreenFS home.
After both upgrades, `metal-run record-breenfs-upgrades FIRST SECOND --sha SHA`
writes `filesystem-two-upgrades.json` beside the second verification boot.

After both verifications pass, run `metal-run reclaim-ext2 FIRST SECOND --branch BRANCH --sha SHA`
with the same install IDs, source and tools. Under its lease, the driver rereads the S21
receipts and accounts for the boot history since the migration return. The firmware checks
the six recorded entries, both GPT copies, and the BreenFS intents in CURRENT and PREVIOUS.
It clears entries 3 and 4, flushes and rereads both GPT copies, then halts. The driver
publishes layout v3 and retires the rescue reference after confirmed power-off.
The manager hides the rescue entry as soon as firmware no longer exposes its ext2
partition GUIDs. The RESCUE files on the ESP and the old filesystem data remain on disk.
The reclaim writes only GPT sectors.

The reclaim boot stores `filesystem-reclaimed.json`. Follow it to successful completion,
then run `metal-run boot --persistent --verify` and follow that boot to confirmed Off.
The idle manager continues to answer test. If reclaim is refused or its capture is
incomplete, preserve the evidence and stop the acceptance for diagnosis.

### Kernel flash and /usr replacement

On a writable format-3 persistent session, `metal-run install-persistent --kernel-only --sha <commit>`
builds a production kernel without a userland image. Use `--branch` for a pinned commit on a pushed branch.
Without either option it builds the current tip of main. `--prebuilt ID` flashes a kernel that
`metal-build-local --kernel-only` built in a lane and uploaded, so the machine does not wait for a
compile. It takes the commit from the payload, which can be on any branch.

The boot host uses the operator's SSH key and the trusted host-key pin from persistent verification.
Through `sudo -n /bin/bput` it publishes `kernel.img` and then `manifest` in `/root/.breenix-flash`
on the BreenFS system partition. Publication includes a file and directory sync. The manifest
arms a unique attempt and contains the kernel commit, image size and SHA-256. It also binds the
attempt to the physical CURRENT note.
The running kernel uses the existing format-3 write fence.

The guest reboots under its existing lease. The manager checks the on-disk ownership, lengths and
SHA-256, reads back the copy on the ESP, and makes it CURRENT before launching it, whether the lab answers or not
("Slot actions"). The image before it stays as PREVIOUS. A loader that returns to firmware triggers a cold reset.

`metal-run` then says what came of it, within a minute of the manager's choice:

- `new kernel up: <commit>`, when init's boot ID on the serial console and over strict SSH are the same, and
  `/proc/1/exe` is `/sbin/init`. The command ends with 0.
- `old kernel up: <commit>`, with the commit that was asked for and what the manager said: a refused or stale flash,
  or, with an older manager, that the lab did not answer. The command ends with 1.
- `no answer by SSH`, with the kernel that the manager chose, or that the serial console shows no choice within
  150 s.
- `the serial console says that the boot manager started <commit>, and the running kernel says that it is <commit>`,
  an error, when the two do not agree.

Without the serial console, the commit in `/proc/version` tells the two apart. The command leaves the machine as it
is, and its receipt with the SSH timings is `live-flash.json` under the persistent boot record. It also publishes the
token as `committed` on BreenFS, which a manager before this one waits for.

A flash needs to know which kernel runs, because that one stays as PREVIOUS. It asks over SSH up to three times, and
then takes what the session's driver recorded at the last start. When neither says it, the flash is refused before
anything is written.

To leave a kernel that starts and does not work, flash again over SSH. If it does not answer, restart the machine and
choose **Breenix (previous kernel)** in the manager's menu, at the machine or on its serial console. A session of
the lab goes on with it. Without a hand at the menu, end the session with `metal-run stop ID` and start the previous
kernel once with `metal-run boot --persistent --entry previous`, or use the network recovery below. Then flash from
there.

Installing the paired manager requires an approved, powered-off network installer boot with
`metal-run install-persistent --kernel-only --recovery --replace-manager`. Confirm the network
test loop and power control before running it. The replacement build takes both EFI applications
from the selected commit, which must declare version-2 or version-3 manager support. The firmware verifies the
manager's SHA-256 and CURRENT, checks or creates the BreenFS partition reference, and writes and
reads back the digest-named EFI file before publishing its boot option ahead of HTTP recovery.
Earlier managers remain selectable in firmware setup. The host records the source commit and
manifest version after matching the firmware's digest receipt. A different source commit can
replace an installed version-2 or version-3 manager. After shutdown, start the persistent session and check
the manager's CURRENT and PREVIOUS serial line against the pre-install slot records.

**Network recovery.** Use `metal-run install-persistent --kernel-only --recovery --sha <commit>`
when the persistent system cannot stage its own kernel. Start with the machine powered off.

1. The manager takes the network boot path under the flash lease. The delivery stub recovers any pending
   slot transaction, checks physical CURRENT and stages only `NEXT.IMG` and `NEXT.TXT` on the EFI system
   partition. Its boot intent keeps CURRENT's selected BreenFS tree and requests a writable root with
   `cmdline persistent_root=rw`. This firmware-only phase stages no test root and opens neither the system
   nor home filesystem. The staging receipt and confirmed power-off hand the lease to verification.
2. The manager promotes NEXT to CURRENT and retains the old CURRENT in PREVIOUS. The driver requires
   the manager's promotion receipt and the selected kernel before accepting the verification boot. That boot
   still has its own milestone checks. The new kernel
   opens the existing named BreenFS tree in place and publishes it as writable `/`. On the first flash
   this is the same tree the old kernel mounted read-only. The seven existing binds at `/etc`, `/var`,
   `/opt`, `/srv`, `/tmp`, `/run` and `/root` keep their original inodes in the system partition's
   default tree. Both trees use one BreenFS writer. The separate `/home` partition stays mounted
   with `nosuid,nodev`.
3. The boot host authenticates over SSH with strict host-key checking and checks init's started services,
   the selected root identity and mount flags reported by `/proc/mounts`, `/home` readability and the exact
   system and home write fence. The verifier has 600 seconds from power-on. A promoted candidate that
   answers SSH and fails its check triggers a slot swap and verification of the restored kernel under the same
   lease. One that does not answer is left as it is; the old kernel stays in the boot menu as PREVIOUS.
   `upgrade-result.json` and each boot's `ssh-verification.json` record the result. Follow the staging boot
   and wait for its `upgrade-result.json` to say `verified` before continuing. A successful staging exit
   only confirms the handoff. A `rolled-back` result confirms recovery to the old kernel.

If staging closed with a successful firmware receipt and confirmed power-off before any verification boot
was requested, repeat `metal-run install-persistent --kernel-only --recovery --sha <same-commit>` once the failure is understood.
For BreenFS the driver checks the earlier request and the CURRENT root ID against the recorded NEXT
before allowing the retry. The stub rechecks physical CURRENT and writes and reads back NEXT again.
A pending slot from another commit or an attempt that already requested promotion requires diagnosis.
A plain `metal-run boot --persistent` leaves it in place.

Ordinary runtime activity resumes when the verification kernel boots. It includes filesystem recovery,
service startup and clearing `/tmp` and `/run`. The flash operates on kernel slots. The writable boot
uses the named BreenFS root and checks its mount points and durable metadata. Its SSH verification
reads the kernel's mount identity. The image-generation completion and factory records are used by
legacy install and rescue paths. A legacy PREVIOUS kernel can still serve its original read-only view
of the same tree on the first rollback.

Before `--paired`, `--replace-usr` or the metal `server/remote-upgrade` suite, export
`BREENIX_DEV_BASE` on the boot host pointing to the directory containing the Mac build's
`btest` and `btest.sha256` (see [development image staging](../../scripts/devbox/README.md)).
The suite passes this environment to each paired deploy. Both the suite and the paired command
check for the files before starting. For `--replace-usr`, also export `BREENIX_E6_DEVBOX`
pointing to the staged version matching the installed runtime.

`metal-run install-persistent --sha <commit> --replace-usr` stages the build on the test root and checks
the physical CURRENT intent in firmware. Start it only after verifying writable CURRENT, with NEXT empty
and the machine Off. The kernel mounts the test
image read-only and grants writes only to the system partition. The installer opens the same named tree and
copies the replacement under `/usr` before removing the old contents. It preserves the image's ownership,
modes, symlinks and hard links within `/usr`. The installed `/usr/share/factory` tree and its generation marker
stay in place so older init binaries continue to see the same factory defaults. The selected root keeps its
`/usr/lib/breenix/rust-current` file in place. Use a build whose installer supports that preservation.
The installer reports completion after a directory barrier. The ESP slots, `/bin`, `/sbin`, the rest of the system tree and the
home partition are outside the replacement, except that a system without `/etc/ssh/sshd_config` gets the image's.
An interruption during publication can leave a partially replaced `/usr`. Repeat the same explicit
replacement from the test image before starting a persistent session.

`metal-run install-persistent --paired [--sha SHA | --branch BRANCH]` clones the running BreenFS root and
stages the kernel with the new generation's `/bin`, `/sbin`, `/lib` and `/usr`. This is the whole-system
upgrade of a writable root. Without `BREENIX_E6_DEVBOX` it keeps the toolchain the running root selects: it
reads that version's `MANIFEST.json` and the `/lib` runtime it lists over the pinned SSH session, and the
build writes them into the new root only after `scripts/devbox/toolchain.py release` matches them to the
commit's E6 pins. A box whose toolchain is not the commit's needs a staged version named by
`BREENIX_E6_DEVBOX`. After the reboot, SSH
confirms the generation and the installer reads back the staged inventory. A pair that answers and fails its
check, or does not answer, stays as it is: the command says so, and one flashes again. The deploy's receipt (`live-flash.json` in the
session's record) records the roots it retained and reclaimed. `metal-run install-persistent --rollback` swaps CURRENT and PREVIOUS with
their respective roots. `metal-run boot --persistent --entry previous` selects the previous pair once.
Kernel-only flashes reuse the selected root. Run paired deployments on your turn with the machine.
The command holds the boot host's live-flash lock. Paired deployment and rollback keep `/home` and shared
state outside the generation. See [paired generations](paired-generations.md) for staging and recovery.

The old image installer remains available to bootstrap a legacy layout and produce the archived migration
and rescue evidence. Its completion records, generation reclamation and carry-local handling apply to
those legacy operations. The tools refuse the legacy image path once CURRENT is writable.

### SSH and the machine state store

The persistent install runs sshd on port 22 and no telnetd: x86 images start no telnet service.

- **Logins** are publickey only (ssh-ed25519, rsa-sha2-256 and rsa-sha2-512 user keys), against the account's
  `~/.ssh/authorized_keys`. The file, `~/.ssh`, the home directory and each directory above it must be owned by root
  or the account and not writable by group or others, and a symbolic link is refused. Key options are not
  implemented, so a line that carries them is ignored. An unknown user is refused. There is no login with a password
  or as root (an account with uid 0), because `/etc/ssh/sshd_config` says so. A machine that has no such file
  gets the image's before a new sshd can run there: from init at each start, a paired flash's trial included, and
  from `--replace-usr` and `bdev sync-userland`, which bring an sshd to an older init. One that is there is never
  written over.
- **Sessions** run as the account: sshd sets its supplementary groups, gid and uid, confirms that root cannot be
  regained, then starts the account's shell as a login shell in its home with `HOME`, `USER`, `LOGNAME`, `SHELL`,
  `PATH` and the client's `TERM`.
- **The host key** is `/etc/ssh/ssh_host_ed25519_key` (RFC 8709), generated from the kernel's random pool on the
  first start that finds no key, root's and mode 0600. sshd prints `sshd: host key ED25519 SHA256:...` on each
  start, on the console and the serial port; compare it with `ssh-keygen -lf` output before trusting the key. A key
  file that others can read, that is not root's, that is a symbolic link or that does not parse stops sshd rather
  than being replaced.

sshd sends its SSH identification before reading the client's (RFC 4253 section
4.2), including for `ssh-keyscan`. It offers, in this order,
`chacha20-poly1305@openssh.com` (draft-ietf-sshm-chacha20-poly1305),
`aes256-gcm@openssh.com` (RFC 5647's packet format with the negotiation in
draft-miller-sshm-aes-gcm) and `aes128-ctr` with HMAC-SHA256, and it applies
strict KEX (draft-ietf-sshm-strict-kex) when the client offers it. chacha20 is
negotiated only under strict KEX, so a client without it gets AES. sshd
answers a key re-exchange the client starts after login (OpenSSH does once a
connection reaches its RekeyLimit), and a connection ends rather than reuse a
sequence number under one set of keys. Its AES is
bitsliced, with no table indexed by key or data. A PTY session creates a session, acquires the slave as its
controlling terminal, sets its foreground group and gives the slave to the
account with mode 0620; the server restores ownership when the session ends.
The [server suite](../suites/README.md#server-host-driven-persistent-categories)
measures these properties from the boot host on a persistent boot.

**The machine state store.** The original ext2 installer used `/.breenix-shared` to seed machine-owned
accounts and SSH keys. Legacy boots that expose the store still reconcile it before sshd starts
(`libs/libbreenix/src/ssh/machine_state.rs`). The live BreenFS system keeps its original writable
`/etc`, along with the existing host key and account files. Changes to site provisioning fields are
handled by the legacy installer. Edit the live account and key files to administer the running system.

| In the store | Reconciled as |
|---|---|
| `etc/passwd`, `etc/group` | Each line replaces the generation's line for the same name or is added; a passwd line with uid 0, or with a uid another account has, is refused |
| `etc/shadow` | The same, once: a line that `/etc/shadow` has taken is removed here, so that a password which its owner changes afterward stays. A store with `.layout-v2` is the `/etc` of v2 generations: a v1 generation removes nothing there |
| `etc/ssh/ssh_host_*` | Copied into `/etc/ssh` with its mode; sshd adds a key it generates here |
| `var/lib/accounts/pending/<account>` | Once the home partition is mounted, added to the account's `~/.ssh/authorized_keys` (home and `~/.ssh` 0700, the file 0600, created when absent), then removed |

The store must be root's and mode 0700, and each file read from it root's and not group- or world-writable (the
shadow file and private keys also unreadable by others); otherwise init prints `[init] machine state refused: ...`
and leaves `/etc` as it was. init reports what it applied as `[init] machine state: ...` lines.

**Legacy operator provisioning.** The legacy image installer reads four private site fields: `OPERATOR_USER`, the
account name; `OPERATOR_UID`, its uid (1000 to 60000); `OPERATOR_PASSWORD_HASH`, a SHA-512-crypt hash of its
password (quoted in the site file, which `sh` sources; a password is refused); and `OPERATOR_SSH_PUBLIC_KEY`, one
`ssh-ed25519` or `ssh-rsa` public key line (quoted; a private key is refused). Additional keys use
`OPERATOR_SSH_PUBLIC_KEY_2`, `_3`, and further positive numbered fields, one quoted key per line; they are
validated and staged in numeric order after the current field. The current field remains the boot host's key
for host-driven runners. It stages them as
`/etc/breenix/operator-account` (root's, 0600) on the install boot's test root, and the installer writes the account
into the store: the uid as uid and gid, a group of the same name, home `/home/<name>`, shell `/bin/bsh` (S12),
membership of `wheel` and the hash, with every key in its pending authorized-key file. An account the store already holds
keeps its line, comment and home included, and must already have the site's uid and gid, or the install is refused
before it writes; its group keeps its members. The site's hash replaces only a password an install locked (`!`), so a
password set on the machine is kept. Each legacy image install stages them again and updates the operator shell; a key already
listed is not added twice and existing authorized_keys bytes are retained. To revoke a site-managed key, remove
it from both the site file and the account's authorized_keys; a key retained in the site file is added again by the legacy installer. First-boot reconciliation validates the
entire pending file before adding any key and removes it only after every key succeeds; a retry keeps keys already
added. The users suite's `operator` category checks every configured key and
measures the result on a persistent boot ([the suites README](../suites/README.md#users--permissions)).
SSH exec requests run through `/bin/bsh -c COMMAND` and return the command status; POSIX scripts use explicit `sh -c`.
Channel data feeds command stdin, and channel EOF closes stdin while output drains (RFC 4254 section 5.3). <!-- claim-lint:ok: scripts/metal/metal_root.py operator_keys validates and stages the configured key list; libs/libbreenix/src/ssh/machine_state.rs reconcile validates the list before authorize_key appends missing keys. -->

**Root-owned live files.** Send bytes with `/bin/bput` into a private directory under the operator's home,
then use a separate SSH command with a PTY to publish the verified bytes through sudo.

```sh
ssh -T "$host" "/bin/sh -c 'exec /bin/bput \"\$HOME/.incoming/tool\" LENGTH SHA256 755'" < ./tool
ssh -t "$host" "/bin/sh -c 'exec /usr/bin/sudo /bin/bput /usr/bin/tool LENGTH SHA256 755 < \"\$HOME/.incoming/tool\"'"
```

Create `$HOME/.incoming` with mode 0700 first. Substitute the byte length and SHA-256 of the local file.
The session shell opens the staged file as the operator. The installed `/etc/sudoers` decides authorization
and whether sudo prompts on the terminal. bput verifies the length and digest and publishes the root-owned file
by same-directory rename. SSH continues to refuse root login. Kernel flashes preserve the live policy file.

The tests' disk (`scripts/test_image.py`) has a test-only key pair of its own (not committed), authorized for the `sshtest`
account (uid 2000, home `/etc/breenix/test-ssh/home`, since `/home` is a separate disk) and for root. The
users suite's `ssh` category logs in with it over loopback, and checks that sshd refuses root's.

### Services

After its boot checks and boot script, init supervises the services in `/etc/breenix/services`
(format and restart policy in `libs/libbreenix/src/services.rs`; the shipped tables are
`libs/libbreenix/src/service-tables/`). On x86 the table holds syslogd, sshd, blogd, `ntp` (the
time client), and the gettys on tty2 to tty6 and the console. The table is a
factory file: on persistent installs init's `etc-reconcile` step installs it, replaces an unchanged
table with the new image's, and keeps a local edit with a `.factory` sibling. A table that
`bdev sync-userland` brings to a running system is installed the same way at its next boot. A paired flash's
trial stages those changes under `/run/breenix/etc` and writes `/etc` only on the committed pair's
boot.

The ARM64 table also holds six gettys. Default ARM64 init selects only services
without login terminals so its desktop startup leaves those gettys out; explicit
`init console` selects the login terminals instead. These scope choices also apply
to `svc reload`, including definitions added under `/run/breenix/services.d/`.

- **Needs.** sshd needs `entropy`: init starts it once a non-blocking `getrandom` succeeds, and
  prints `[init] random pool ready; ...`. The time client needs `network-up`: `/proc/net/pnp`
  shows a DHCP lease or a manual configuration. A waiting service holds up nothing else, so the
  gettys start on the first pass whatever the pool's state (#2086). claim-lint:ok: `start_due` and `conditions` in
  `userspace/programs/src/init_services.rs`.
- **Restarts.** A service restarts by its policy (`always`, `on-failure`, `never`) 1 s after it
  exits. Each further failure within 10 s of starting doubles the wait (2, 4, 8 s); the fifth in a
  row prints `[init] NAME is crash-looping: ...` and the service then restarts every 60 s until a
  run lasts 10 s. sshd sets SO_REUSEADDR, so a restarted sshd binds port 22 while its
  predecessor's sessions remain. claim-lint:ok: `after_exit` and its host tests in
  `libs/libbreenix/src/services.rs`.
- **Stopping.** `svc stop` sends SIGTERM and, after the service's stop timeout (5 s unless the
  table says otherwise), SIGKILL; a stopped service stays stopped until `svc start`.
- **State and control.** init publishes `/run/breenix/services` (one line per service: state,
  pid, starts, first start, last exit) and serves `/run/breenix/svc.sock`. `svc` reports the
  state to any account; `svc start|stop|restart NAME` is allowed to root and to the account the
  service runs as (checked with SO_PEERCRED), and `svc reload`, which reads the table and
  `/run/breenix/services.d/*` again, to root. Definitions under `/run` last until the next boot.
- **What fails ends nothing.** A table that cannot be read whole, or that has no service,
  refuses the reload, and a reload with a wrong stanza removes nothing. The control socket, its folder,
  and the state are tried again each second, also when somebody removed them, and
  a line after the answer says `done, but not recorded` until then. At most 48 requests of users wait,
  and 48 of root. Rescue mode (run level S) always has the console's getty, also a disabled one, and
  `svc reload` only checks the table there. Services whose needs go in a circle stop in any order at a
  shutdown. claim-lint:ok: `tests/init_requests_test.py`, `tests/init_shutdown_test.py`.
- **Rescue mode and tty6 ask for root's password.** Their gettys run sulogin(8) and not login(1), so root gets in
  there whatever `/etc/pam.d` says. sulogin lets nobody in while root is locked, as in an image as it ships, so both have
  login(1) then. For an empty password sulogin takes Enter, so only rescue mode has it then, and tty6 has login(1), which
  refuses. init looks at each start of the getty. claim-lint:ok: `rescue_login` and `as_it_starts` in
  `userspace/programs/src/init_services.rs`, `tests/init_requests_test.py`.
- **There is always a way to sign in.** While no getty, sshd, or bdm runs or is about to in the
  present mode, for whatever reason, init has a login of its own on the console (`console_login`), and
  says why there and in its log. It ends when another one has run for 10 s, or waits for the console,
  and nobody is signed in there. claim-lint:ok: `keep_a_login` in `userspace/programs/src/init_services.rs`
  and its tests in `tests/fixtures/init_requests.rs`.
- **What should run, and what does.** Each start, and the check of its needs, takes the definition in
  the last table that was read whole. The one that the process was started with only says how it
  reloads and stops. claim-lint:ok: `a_start_takes_what_the_last_table_says` in
  `tests/fixtures/init_requests.rs`.
- **Notices.** Until the console's getty starts, init prints its supervisor notices on the console,
  so the boot's ordered markers stay there. From then on the routine ones (a service started,
  exited, killed, restarting, stopped or recovered, a terminal session on a virtual terminal, the
  random pool or the network becoming ready, a table reload) go to `/var/log/init.log`, each record
  headed with the supervisor's monotonic clock in milliseconds, so they never land in a console
  session. The console keeps its own session's start and end, the crash-loop report (also logged)
  and the sshd receipt. An init that publishes no state (`init console`) keeps
  every notice on the console. claim-lint:ok: `Notices` in `userspace/programs/src/init_services.rs` (#2282).

`init console` supervises only the table's gettys. The [server suite](../suites/README.md#server-host-driven-persistent-categories)
measures the services on a persistent boot.
On an ARM64 persistent install with a locally edited services table, reconcile the
new getty definitions from its `.factory` sibling into the local table before
using `init console`; preserving the edit also preserves a table without gettys.

### Persistent logs

init captures each table service's stdout and stderr through separate pipes,
and writes records tagged `[stdout]` or `[stderr]` into `/var/log/NAME.log`.
A service gets EOF on stdin; getty copies its own diagnostics to its log before
execing login, whose terminal traffic stays on that terminal. Daemon output stays in
its service log, including the SSH host-key fingerprint. The supervisor emits
only complete sshd listening receipts for serial boot gates. The server suite reads the current
boot's protected sshd log over the leased SOL console before trusting its SSH key.

Each file starts with `BREENIX-LOG 1 boot=ID source=NAME limit=262144 archives=4`.
init publishes the ID in `/run/breenix/boot-id` and prints it on the console.
Files are 0640 root:adm, synced after each batch, and rotated before a batch
would exceed 256 KiB. The active file and four numbered archives are retained;
a new boot archives the previous boot's active file before writing its header.
`/var` is shared machine state, so the files survive a reboot and an upgrade.

A stream line over 4096 bytes is discarded through its newline and records
`lost lines=1` with the stream and reason. init counts failed pipe-log writes and
reports them on the next successful write. An unavailable log sink does not block
service startup: init drains the pipes, counts discarded lines and retries the sink.
syslogd takes the messages of logger(1) and of the commands that log at `/dev/log`, a link to
the socket `/run/log`, and writes them as
`/etc/syslog.conf` says: those of the auth facilities to `/var/log/auth.log`, the others to
`/var/log/syslog`. blogd rotates both files at 1 MiB and keeps four archives of each. For
journalctl(1), syslogd also keeps every message in `/var/log/journal`, with a number, the boot, the
time since its start, and the process and user that the kernel names as the sender. It rotates
those files itself.
blogd drains `/dev/kmsg` to learn whether the kernel logged anything, and only then, or after
a minute, reads `/proc/kmsg-sequence`, a
root-only snapshot carrying absolute raw-byte offsets and a hex payload, to
append new kernel records to `kernel.log` with the same format and rotation.
When the ring has overwritten unread bytes it records the exact missing byte
count and `lost lines=unknown`, because the overwritten newlines are unavailable.
blogd checkpoints under `/run/breenix`, keyed by the boot ID. Its cursor starts
with `BREENIX-KMSG-CURSOR 1 boot=ID next=N`, followed by five output-file rows
(device, inode and committed length, or `-`) and the binary partial-line state.
Private hard links under `/var/log/.kernel-log-cursor` pin those committed files
across rotation. Recovery rolls back uncommitted appends before replaying input.
If only the pins were removed, matching live files rebuild them; missing or
shortened output records `lost lines=unknown reason=cursor-output-changed` and
resumes at the saved input cursor rather than abandoning the service.
On I/O failure blogd retries recovery at 250 ms intervals, reports the failed attempt
count on recovery, and replays input still present in the kernel ring. Ring loss
uses the byte-exact overrun record above; these retries do not count discarded
pipe lines. It finishes a batch before honouring SIGTERM so service restarts
resume the same stream. The existing `/proc/kmsg` text interface is retained.

### Orderly reboot and power-off

`sudo /sbin/reboot` and `sudo /sbin/poweroff` ask init over its service control
socket; SO_PEERCRED restricts shutdown requests to root. The operator uses the
ordinary sudo password policy. New service starts and reloads are refused once
shutdown starts. init stops dependents before providers, keeps blogd to the end,
uses each service's TERM-to-KILL timeout, terminates remaining sessions and jobs,
reaps them, and drains service output before entering the kernel's reboot call.
A failed drain or filesystem barrier refuses the transition and init resumes the
services that shutdown interrupted, restoring login and SSH access. A mount
already fenced read-only remains read-only for repair.

The kernel writes back shared mappings and deferred inode work, flushes the home
and root devices, persists and reads back their clean superblocks, then fences
writes with a read-only remount. Writable mounts first persist a dirty superblock;
`/proc/breenix/filesystems` reads that state directly from the devices. The next
boot reports the state it read before marking each writable mount dirty again.

The lab authenticates the final receipt with a host-generated capability in
`/etc/breenix/power-token` (0400 root). The installer refreshes it from the private
staging file; it is not a factory default or a site value in the repository.
Each init creates a fresh random 256-bit boot ID. The shutdown receipt carries
SHA-256 of the fixed-length protected seed and boot ID, keeping the seed private
([shutdown implementation](../../kernel/src/syscall/reboot.rs)). The driver derives the same per-boot nonce and rejects receipts from
earlier boots. The nonce is emitted only after the logger and sessions stop.

The x86 reset uses the validated FADT RESET_REG and RESET_VALUE (ACPI 6.5 section
4.8.3.6). Power-off follows the server plan: the halted kernel emits its clean
shutdown receipt and the leased lab driver powers it off. A system without
`/etc/breenix/power-token` has no such driver, so there the kernel enters ACPI S5
itself, with the sleep types of the constant `_S5_` package in the DSDT. If the
tables do not say how, or the firmware does not give its PM1 registers over (SCI_EN
stays clear), the request is ENODEV before the file systems are made read-only.
A requested reset keeps the persistent session and lease through firmware and
the return to SSH on the selected slot; the case requires clean state readback
from that autonomous return. Power-off readback uses a new leased boot. A panic keeps its failure capture and uses the
prepared reset register without acquiring filesystem locks; it does not claim a
clean shutdown. `--inject panic-reboot` builds the dedicated fault feature and
records the panic and its autonomous reset, retaining a failed boot verdict.

The reboot category at `f5891f6b` passed 6 of 6 cases, with matching kernel and
tools identities, in the record ending at `20261024T094505Z-metal`. Its requested
reboot returned to SSH within the same session with both prior superblocks clean;
the power-off readback, refusal recovery and panic reset also passed. This record
precedes the IRQ4 receive repair; acceptance of the later PR head is recorded in
PR #2321. Raw captures and host-category records remain in the private boot store.

The host-driven [reboot category](../suites/README.md#server-host-driven-persistent-categories)
checks both orderly transitions and the separate panic fault boot.
### Synchronized time and UTC RTC

The time service uses the private site's `SNTP_SERVERS` field (up to eight
space-separated DNS names or IPv4 addresses), staged as
`/etc/breenix/sntp-servers`. An empty field selects DHCP option 42, exposed as
`ntpserver` lines in `/proc/net/pnp`. There is no built-in public server or
fallback address. The installer publishes site configuration into shared `/etc`
so upgrades can update it independently of generation factory defaults.

`ntp_client` runs after network-up, polls hourly after success, and backs off
from 16 seconds to an hour on failure. Endpoint polling bounds survive daemon
restarts within the boot. RATE extends the server's backoff; DENY and RSTR
suppress it for that boot. It checks response source and origin, timestamps,
leap state, version, stratum and synchronization distance before applying a
sample. The first correction steps without an offset limit; later corrections over
1000 seconds are refused. Unauthenticated SNTP trusts
the configured LAN time source; it supplies no cryptographic authentication.

The first synchronization of a boot steps the clock. A marker in `/run` says that it was,
including across service restarts. Later corrections of less than 0.4 s use the kernel's finite
500 ppm slew through the native `adjtimex` single-shot ABI, and larger ones step; monotonic time is
unchanged.

The client also learns how fast the clock runs (`userspace/programs/src/clock_rate.rs`). It
compares two answers with the time between them on CLOCK_MONOTONIC_RAW, which no correction
reaches, weighs that against what it knew, and sets the rate with ADJ_FREQUENCY, at most 500 ppm.
`/var/lib/ntp/ntp.drift` keeps the rate for the next boot, in ppm as ntpd's file does. An x86-64
kernel measures its counter's frequency at boot, corrects it once, and names it in `/proc/cpuinfo`. That
frequency is in the file too, so what the kernel corrects by itself is not corrected twice. An answer that
differs from the known rate by more than 15 ppm, or by more than 2 s from the battery clock at the first
synchronization, changes nothing until another answer agrees with it. The client asks for that one 17 s later.
A rate that is far from the known one is set when two hours in a row have measured it, because a single hour
can also have a pause of a virtual machine in it. A clock that is wrong by more than 500 ppm gets those, and
each hourly answer steps it by the rest.

After a step or a slew, the client tells the kernel how wrong the clock can be and
that it is synchronized (`adjtimex` ADJ_MAXERROR, ADJ_ESTERROR, and ADJ_STATUS).
The UTC calendar is written through the root-only
RTC_SET_TIME ioctl, preserving CMOS format and 12/24-hour mode while clearing hardware daylight
adjustment and update inhibition. The write also starts the CMOS clock's second:
the divider is held in reset over it, so the next second comes half a second
after the write (MC146818A), and the client writes when half of a second is over.
The CMOS read cache is invalidated after a write. ARM64 QEMU uses the PL031 load register;
firmware RTC writing on the persistent VMs belongs to the D6 catch-up.
`ntp_client --status` reports live clocks and synchronization state as JSON, with the number of steps
since the boot, or since somebody set the time by hand;
`--watch SECONDS` samples them, and root may request an administrative
`--once --server NAME [--port PORT]` synchronization under the same step and
slew rules. The [server suite](../suites/README.md#server-host-driven-persistent-categories)
measures UTC offset, the real hourly poll, rejection behavior, live slewing and
the RTC after reboot.

### Persistent sessions

`metal-run boot --persistent` takes the lease (test boots queue behind it), powers the machine on without the
override, and lets the manager boot the persistent entry. It keeps the machine on with no deadline until `metal-run
stop ID` or a power-off the driver observes (the operator shutting Breenix down). The framebuffer console with six
virtual terminals and getty, and ssh, are the interface. `--run 'CMD'` (repeatable) makes it an unattended check: the
driver refreshes the login prompt with a newline and logs in over SOL with the staged console account.
Each command runs through `/bin/bsh -c` with the login environment and working directory; commands
use separate child shells. A nonce-tagged exit status must report status 0 before the next command
(including the final `sync`) starts. A returned prompt without a status fails the run.
The driver logs out and powers off after all statuses arrive; a deadline before login
reports that commands did not run.

An operator who powers the machine on at the machine gets the same session: the manager's question finds no lease,
so the server takes the lease for a persistent session and starts its driver, which captures the console from then
on. The reaper therefore powers off a machine that is on without a lease only after it has seen it that way for
120 s, which covers POST and the manager's question; firmware setup is entered from the manager's menu, so the
session already holds the lease when setup runs.

Each persistent boot is recorded and scored like a default boot, with boot shape and mode `persistent`: the boot
manager's milestone, the kernel's storage milestone for the system and home partitions, `fb-console`, `xhci`,
`usb-keyboard` and the login prompt. These stages are automated; normal operator usage adds no stages or results.

The resting-state policy is off by default. The boot host's `host.env` may set
`BREENIX_METAL_RESTING=on` to enable it; deployment passes this setting
to the machine service. When enabled, the service starts the current persistent entry through the ordinary boot
loop when the queue is empty.

The machine service must load a changed policy while no boot holds the lease.
Deploy with `--restart` only at that idle point. Release the shared branch-tools
lock at power-off and leave the owning lane's tools deployed. Replacing the policy source disables
its loaded revision's idle admission until an idle service restart loads the
replacement; a running boot keeps its driver and lease.
The [resting-state category](../suites/README.md#persistent-resting-state-s20-amended-by-s25)
covers this policy; run it when a change can affect that behavior.

### Measured on the R240

Historical boots before the review repairs, on 2026-10-19 and 2026-10-20, through the boot loop. These do not
validate the changed root refusal, ESP capacity, configuration recovery or slot transaction:

| What | Result |
|---|---|
| The manager's screen | 1024x768, 76 columns of 9x20 cells; read back identical on each start checked (14 rows, 1064 glyph cells) |
| The firmware | Two HTTP boot options with vendor device paths (no URI node), no setup option, and `OsIndications` boot-to-setup not offered |
| The one-time install | The stub wrote the layout as 399 extents (639,446,016 bytes), each read back identical, reconnected the disk, and made `Breenix boot manager` the first of three options in `BootOrder` |
| The lab's answer | DHCP bound in about 2.0 s, the HTTP answer in 2 to 3 ms |
| The test path | 12 of 12 test boots through the manager: `LoadImage` of the port answered `EFI_NOT_FOUND` (with the child's URI node kept or replaced), the manager set `BootNext`, and the firmware requested the boot image 67 to 68 s after power-on (about 33 s under the one-time override) |
| Test boots on the layout | Suite `all`: 15 of 15 suites, 2,275 cases; its cold readback: raw disk checks passed=5; tests mode: 13 of 13 milestones, 272 stages; default mode: 10 of 10 milestones |
| Console mode on the layout | 1 boot, exit 1: SOL dropped a byte of the challenge's computation command while the shell echoed it (#2105), so its answer did not match; the challenge now types a few bytes at a time |
| Upgrade | Two upgrades through the manager; each migration copied 236 files, 20 directories and 198 hard links (78,768,091 bytes), kept `/etc` and `/root`, and left out 1 name that is not UTF-8 (#2102); each verification boot committed `NEXT` and booted it to the login prompt (persistent-install 9 of 9 stages) |
| Rollback | The manager swapped the slots and booted the previous kernel on the system and home partitions to the login prompt |
| Files kept | A file in `/root` and one in `/home`, written in a persistent session, read back unchanged after 8 test boots (2 of them testing-kernel boots), a cold readback, an upgrade and a rollback |
| The write fence | The fault-test kernel's writes to the sector before and the sector after the test root were refused, and its write inside the test root was written |

### What other tools and kernels do on this disk

Measured on the R240 on 2026-10-20, while the disk carried the persistent layout:

- **Tools without this layout** (origin/main's before this lands) read the old whole-disk storage record from
  `disk.json` to stage a boot, find the persistent record there instead and stop at `Assembling the image` with
  exit 130, before power-on (4 of 4 boots of main). Past that step their stub would compare LBA 0 with the old
  record, find the protective MBR and refuse the disk before any write.
- **A kernel from before this change, delivered by this change's tools**, cannot read the format-2 intent. Its
  default and console boots panic when the RAM disk does not hold whole sectors of a root image, and its tests boot
  finds no BXTEST disk; it finds the GPT, mounts no root and does not write the disk (4 of 4 boots of main, exit 1).
- **This change's kernel on the old whole-disk format** refuses its root (`[storage] root refused: the boot intent
  names no root partition`), because it mounts only the partitions the intent names.
- **The recovery install of tools without this layout** (`--disk install`) zeroes LBA 0 and copies its RAM disk from
  LBA 1, which removes the protective MBR, the primary GPT and the start of the EFI system partition, and its
  driver writes `disk.json` in the old format again (run once, on 2026-10-20: 268,435,456 bytes written from LBA 0
  and read back identical). The backup GPT and the partitions' later sectors stay on the
  disk until the next one-time install rewrites them. UEFI 2.10 (section 5.2.3) puts a GPT behind a protective MBR
  in LBA 0, which then holds the storage record instead.

**Legacy bootstrap.** The original one-time install uses
`metal-run install-persistent --migration-image --sha <commit>` on the old layout.
Existing persistent layouts use the kernel flash described above.

## Clean-room rule

Drivers for this machine are written only from published documents: the device vendor's programmer's reference
guides, the PCI, PCI Express and MSI specifications, the UEFI and ACPI specifications, and the relevant IEEE 802.3
clauses. Work on this target does not read or adapt Linux, BSD, vendor or QEMU driver source, or traces of them. A
Linux image used to measure platform facts carries no network or storage driver. `metal-hang.efi` is written from the
PE/COFF specification: a PE32+ EFI application whose position-independent code writes one line to COM1
(`metal-hang: interrupts masked, halting`), masks interrupts and halts, halting again after an NMI returns; its base
relocation directory holds one empty block.

## One-time setup

`metal-setup` applies these once, under the machine lease, and reads them back (`metal-setup readback` exits 0 only
when each row matches). They are firmware and controller settings; they write no disk.

| Setting | Value | Why |
|---|---|---|
| `HttpDev1EnDis` | Enabled | Creates the HTTP boot device the `UefiHttp` override uses |
| `HttpDev1Interface` | the site's `HTTP_DEV_INTERFACE` | The cabled port |
| `HttpDev1Protocol` / `HttpDev1VlanEnDis` / `HttpDev1TlsMode` | IPv4 / Disabled / `None` | Plain HTTP on the local network (claim-lint:ok: `None` is the BIOS registry's value name for no TLS, as `scripts/metal/metal_lib.py` sets it) |
| `HttpDev1DhcpEnDis` / `HttpDev1DnsDhcpEnDis` | Enabled / Enabled (`HTTP_DEV_ADDRESSING=dhcp`) | The device takes its own address; the DHCP server is left as it is |
| `HttpDev1Uri` | the site's `BOOT_URL` | Fixed for good |
| `SerialComm` | `OnConRedirCom1` | Firmware text on the SOL UART (`SerialPortAddress=Serial1Com2Serial2Com1`, kept, puts the SOL device at COM1) |
| `ErrPrompt` | Disabled | POST does not stop for an error prompt |
| `AcPwrRcvry` | Off | After a power cut the machine stays off |
| `EmbSata` | Site `SATA_MODE` (default `AhciMode`) | The operator's ruling keeps SATA on in AHCI mode; pre-flight checks the selected value. The kernel sends the SSD no commands: AHCI does not attach where PCI INTx routing is unknown |
| `UsbPorts` | AllOn | Host USB ports available for the local keyboard |
| `GenericUsbBoot` | Disabled | Disable generic USB boot |
| `EmbVideo` | Enabled | Firmware framebuffer and local video output |
| `InternalUsb` / `UsbManagedPort` | Site `INTERNAL_USB` / `USB_MANAGED_PORT`, read fresh before setup | Preserve and check the internal port and management-only USB port as found |
| Lifecycle Controller `CollectSystemInventoryOnRestart` | Disabled | Shorter POST |

Kept as they are and checked before each boot: `BootMode=Uefi`, Secure Boot off, `SerialPortAddress`,
`RedirAfterBoot`, `BootSeqRetry`, `ProcX2Apic` and the management controller's console settings. The controller's own setup is not described here.

**The controller re-reads BIOS values only while it collects inventory on restart.** With that collection off, a
settings job applies but the controller goes on reporting the old values (and lists them as pending), and the
pre-flight would refuse each boot. So `metal-setup apply` turns collection on for the power cycle that applies a
settings job, waits until the controller reports the new values with nothing pending, powers off and turns
collection off again; `metal-setup apply --refresh` runs the same cycle without a job. The controller answers 503
while it collects inventory; the setup tool retries. claim-lint:ok: observed on L0's setup, where the job completed
and the values read stale until one refresh cycle; the read-back then matched 30 of 30 rows.

**After a settings job, the controller keeps a completed job's record and with it a short list of "pending" values
equal to the current ones** (`BootMode`, `EmbSata`, `SecureBoot`, `SecureBootMode`, `SecureBootPolicy` here). While
that list stands it refuses a new settings job and a clear ("pending configuration values are already committed"),
and it may apply the list as a job of its own on the next power-on. So `apply` deletes its own completed job's record
after the refresh, and when it meets such a list it deletes the records of completed BIOS-configuration jobs (never a
scheduled or running one) before creating a job. Pending values that equal the current ones count as no change in
the read-back. The first power-on after a settings job runs POST twice (about 105 s instead of 33 s). claim-lint:ok:
seen after 3 of 3 settings jobs in L0's setup records.

### Saving and restoring firmware settings

Before any setup write, `apply` saves `<setup-id>-original.json` (mode 0600) in the private setup store.
It includes the applied BIOS attributes, the complete pending attribute map (including entries equal to current),
the requested BIOS values, and the management and inventory attributes setup can change. Unapplied BIOS
changes stop setup before writes: resolve them separately, then retry. Setup never commits someone else's pending job.
Copy this receipt to the effort's private evidence folder before changing the machine again. claim-lint:ok:
`SetupOriginalsTest` in `tests/metal_tools_test.py` checks the saved pending map and refusal to apply it.

Restore under the same machine lease and heartbeat used by `apply`, with power off and no staged payload.
Compare the receipt's `requested` with `bios` to identify the attributes setup changed; patch just those attributes
back to their saved `bios` values through the queued BIOS Settings path. Use the existing OnReset settings job,
inventory-on-restart refresh, completion polling and power-off sequence, then read back each restored attribute.
Do not restore unrelated attributes changed by another lane. After deleting only the completed restore job's record,
clear its no-op pending entries and re-stage the receipt's original `pending` map with OnReset apply time.
Retain any returned pending job without triggering it or powering on; read the pending values back against the receipt,
and restore the saved management and inventory attributes through the queue. Retain
both read-backs privately. A restored baseline may deliberately fail the current pre-flight; do not boot until the
operator resolves that difference. No restore step writes storage.

### Local console definition

The `metal-console` effort follows storage with `fb-console`, `xhci`, `usb-keyboard` and `console-login`.
Their stage lists cover RAM-disk, install and disk-root shapes, subject to each milestone's `bootModes`.
Only automated stages are measured (operator ruling S16, 2026-10-21). `usb-keyboard` measures attach,
detach and re-attach; `console-login` measures the eight stages driven over SOL. Every remaining marker
and its order are unchanged. Normal keyboard usage is outside the test count and matrix; any problem
found during that usage is a bug report. <!-- claim-lint:ok: docs/metal/boot-path.json retains the automated markers and order; tests/metal_tools_test.py exercises missing and reordered console output. -->
Automated console boots use `--mode console --input sol`. Staging selects `/sbin/init console`,
which detaches init's controlling terminal and respawns `/bin/getty` with the shell mode's one-second rate limit.
Getty creates a session, opens the console, acquires it as the controlling terminal, installs descriptors 0–2,
sets canonical termios and checks the foreground group. It executes login, which reads with echo disabled and
starts the session through the accounts library ([logins and administration](../users/login.md)): the staged
SHA-512-crypt hash, the account's groups and IDs, the terminal, the umask, its home and the shell with a login
argv[0] and a fresh environment. Missing, locked, expired or unsupported shadow entries refuse authentication.
Root logs in on the console with its own password; `ROOT_LOGIN` governs only root's logins on other lines
(ruling S14). Before each prompt getty revokes the console from the descriptors the last session left open on
it (`vhangup`).

The private site file supplies `CONSOLE_USER=root` and a generated `CONSOLE_PASSWORD`; the operator's
copy belongs in their private credentials store. `CONSOLE_IDENTITY_KEY` is a separate random 32-byte key
encoded as 64 lowercase hex digits. The kept credential identity is an HMAC-SHA256 under that key,
so records alone do not provide a password verifier. These fields are host-only. Staging builds a fresh random
salt and hashes through a host helper compiled from the same Breenix SHA-512-crypt code used by login.
It writes and reads back `/etc/shadow` with root ownership and mode 0600, setting that password for root (su's
target) and for the users suite's wheel fixture `uw`, each with its own salt, and keeping the image's other lines.
The cached image has no password. On an image that carries `uw`, the console account is `uw`, so the challenge
exercises an ordinary account's login, and root is reached with `sudo` or `su -`. An image from before the users
effort's login milestone has no `uw`, and the console account is root.
Passwords reach the helper and SOL input over stdin, without command arguments or event text.

The SOL challenge logs in as the console account. It requires a wrong password refusal before the successful
authentication, the whole answer line `metal-login-ok 42`, the root-only `/proc/fbcon/check` (through
`sudo cat /proc/fbcon/check` and the same password when the account is `uw`) showing the screen matches its shadow
with that answer on a row,
logout (init's `[init] console session ended; restarting getty` line) and a new login prompt, which getty writes only
after it has reacquired the console as its controlling terminal. Getty draws its first prompt on a cleared screen
(CAN, RIS, then CUP and ED 2, so an unfinished control string and the last session's pen and modes are gone too) and keeps its `[getty] console acquired` marker in its service log, off the screen. Its run records `input: sol` and
`evidenceEligible: true`.

The recovery form `--mode console --input sol --disk install` remains available.
Ordinary console requests install a fresh physical root with the current userspace
build and credentials before each boot. The current boot payload selects session
or measurement behavior.

### The USB keyboard

`kernel/src/drivers/hid_boot/` and `kernel/src/drivers/xhci/keyboard.rs` drive a USB HID boot keyboard on a
root port of the clean-room xHCI controller. They are written only from xHCI 1.2, USB 2.0 chapter 9, HID 1.11
and the HID Usage Tables; their comments cite the sections.

- **Attach.** After the port census, and for each connection a Port Status Change Event reports later, the
  driver looks in the device's first configuration for interface class 03, subclass 01, protocol 01 at
  alternate setting 0 and its interrupt-IN endpoint. It issues Configure Endpoint for that endpoint (the
  interval converted as the Endpoint Context's Interval field, xHCI 6.2.3, gives it), and only after that command succeeds sends SET_CONFIGURATION
  (xHCI 4.3.5), then Set_Protocol(Boot) and Set_Idle with an indefinite duration to that interface number,
  then the LED state with Set_Report(Output). It prints `[usb] boot keyboard attached:` with the port, speed,
  interface, endpoint, whether the keyboard accepted the LED report, and the EP0 resends (`ep0-retries`) and
  device resets the attach took. Set_Report is optional for a boot keyboard, so a refusal is reported, not fatal.
- **Address and EP0 recovery.** After Address Device the driver waits the 2 ms SetAddress() recovery interval
  (USB 2.0 9.2.6, "Set Address Processing"), which xHCI 4.6.5 leaves to software, before the first request to the new address. A
  control transfer that halts EP0 (Stall, Transaction Error, Babble or Split Transaction Error) is recovered
  with Reset Endpoint and a Set TR Dequeue Pointer onto the next Setup TD (xHCI 4.6.8, 4.8.3), then sent again
  50 ms later (the USB 2.0 9.2.6 "Standard Device Requests" bound), up to three attempts; the device clears a protocol stall on that
  SETUP. A descriptor read that comes back short does not halt EP0: once its Status stage completes
  (xHCI 4.10.1, "Short Transfers"), it is sent again on the same terms. Each resend prints `[usb] slot <n>: EP0 request <setup
  packet> completed with code=<c> on attempt <k>; sending it again`. A request that the device leaves unanswered
  for 3 seconds is taken back with Stop Endpoint and the same Set TR Dequeue Pointer (xHCI 4.6.9, 4.6.10), so
  the next request reaches the device; a device that ignores a request for its name is set up without the name.
  When the keyboard still refuses its
  configuration, or a reattach's enumeration fails, the slot is disabled and returned and the device is reset
  and enumerated again (xHCI 4.10.2, "Stall Error" on control endpoints), at most twice per attach.
  The port census does the same when an enumeration fails, Address Device's USB Transaction Error (code 4)
  included (#2495): `[xhci] port <n>: resetting the device (<k> of 2)`, then a fresh slot. Those resets count
  against the two that configuring the device may use. A device that is still not enumerated after them, or
  whose slot cannot be reclaimed, is left out: the driver logs `[xhci] port <n>: not served`, and the other
  devices work. The controller stops only when it no longer completes a No Op command after such a failure.
  The census then ends with `[xhci] port census incomplete:`, which a boot's acceptance does not take for the
  `[xhci] port census:` line of a census that enumerated each connected device.
  An x86 testing kernel (`--features testing`, a `metal-run boot --mode tests` boot) first addresses
  the device, disables its slot, then tries Address Device on a fresh slot without resetting the USB device.
  It first initializes the fresh slot to Default with BSR=1, which sends no USB request (xHCI 4.6.5).
  The device no longer answers address 0. The oracle requires the real code-4 command completion
  and Default slot state before reclaiming the slot and resetting the port, then reports
  `[TEST:xhci:census_address_recovery:PASS]`, or a `FAIL` that ends the boot.
- **Reports.** One interrupt-IN TD is posted at a time. A report must be 8 bytes; one of any other length is
  ignored. Presses and releases are the differences between consecutive reports, and an ErrorRollOver report
  leaves the previous keys standing. Each usage, and each modifier bit, becomes a key event with the published
  `input-event-codes.h` key code for the usage's name, reported to the input core (`kernel/src/input/`) with
  modifier releases and presses ahead of the array's. Typematic is the host's: 500 ms, then one repeat (value 2)
  each 33.3 ms; the lock keys do not repeat. The console keymap turns the events into bytes and console actions
  (`docs/console/contract.md` sections 5.5 and 9), and the keyboards' LEDs show its Num, Caps (the foreground
  terminal's) and Scroll Lock state, sent to each attached keyboard when a report changes it.
- **Into TTY 0.** The console's key bytes are tagged as USB keyboard input; a byte the terminal's discipline
  refuses (its lock is held) waits in the terminal's keyboard queue, which the console's render thread offers
  again. `[hid] first key report`, `[hid] typed into the console tty: <n> bytes` and TTY 0's
  `[console] first input byte input=keyboard` print once each, for the first key after the replug exercise, so
  a key pressed earlier is not reported first; no key value is logged.
- **Detach.** A disconnect, a disabled port or a new connection on a keyboard's port tears the device down:
  Stop Endpoint for EP0 and the keyboard endpoint, the slot's transfer events discarded once those commands
  complete, Disable Slot, its DCBAA entry cleared, and then its contexts, rings and buffers returned to the
  frame allocator. The keys and modifiers it held are reported released, and its repeat goes with it.
  `[usb] boot keyboard detached:` gives the page count. When the controller does not complete Disable Slot, the memory stays pinned.
- **The replug exercise.** On a `console` boot, as init starts the console target, the driver detaches and
  reattaches each boot keyboard ten times, so both paths run on the machine and an intermittent reattach shows:
  with port power control (HCCPARAMS1.PPC) it powers the port off and on and attaches the connection the port
  then reports; without it, it disables the port and resets it. `[usb] replug exercise: port <n>: reattached
  <k> of 10 rounds` closes the exercise. The `usb-keyboard` milestone's stages are
  the attach, the detach and the second attach.
- **Hubs.** A keyboard behind a hub is attached like one at a port of the machine ([USB](../devices/usb.md)). The
  replug exercise takes only those at a port of the machine.

The pure parts have host tests in their own files, run with `rustc --edition=2021 --test` on
`kernel/src/drivers/hid_boot/{report,queue,interface}.rs` and `kernel/src/drivers/xhci/spec.rs`.

## Files

The **site file** (inside the service container, 0600): the management controller's values,
`INTERNAL_USB`, `USB_MANAGED_PORT` (fresh as-found BIOS values), `SATA_MODE` (`AhciMode` under the current disk policy), `BOOT_URL`, `HTTP_LISTEN_PORT`, `HTTP_DEV_INTERFACE`, `HTTP_DEV_ADDRESSING` (`dhcp`, or
`static` with `HTTP_DEV_IP`, `HTTP_DEV_MASK`, `HTTP_DEV_GATEWAY`), `REDACT_IDENTIFIERS`, and for
`install-persistent` and for users suite boots (staged as the test root's `/etc/breenix/test-ssh/operator-account`, which
`users-hostssh` answers from the boot host) `OPERATOR_USER` and `OPERATOR_SSH_PUBLIC_KEY` ("SSH and the machine state store"),
with `OPERATOR_UID` and `OPERATOR_PASSWORD_HASH` for `install-persistent` only. It must also
be valid `sh`, because `metal-sol` sources it. `SERVER_SSH_HOST` names the persistent server for host-driven server suite checks,
and `OPERATOR_PASSWORD`, the operator's own password (host-only, like `CONSOLE_PASSWORD`; the operator's copy belongs
in their private credentials store), lets the users suite's host-run `operator` cases type it for `sudo` and the console.

The **host file** (on the boot host): `METAL_INSTANCE`, `METAL_IMAGE`, `METAL_CPUS`, `METAL_MEMORY`, `METAL_LISTEN`
(the published address and port), and the build container's `BUILD_INSTANCE`, `BUILD_REPO`, `BUILD_RUST_FORK`,
`BUILD_CACHE`, `BUILD_ROOT`.

## In-band hardware watchdog

On x86 metal, SMBIOS Type 38 supplies the KCS data port and register spacing.
The delivery stub and installed manager carry UEFI's SMBIOS entry-point pointer
to the kernel in a GUID-identified ACPI UEFI data table (UEFI 2.10 Appendix O).
The kernel validates the ACPI and SMBIOS entry-point checksums, table extents
and structure lengths before decoding Type 38 (DMTF DSP0134, IPMI Appendix C1).
A fixed KCS SPMI table is also supported when firmware provides one. A CPU-pinned kthread is its sole owner. The transport sends Get
Device ID, Get Watchdog Timer, Set Watchdog Timer and Reset Watchdog Timer only
([IPMI 2.0](https://www.intel.com/content/dam/www/public/us/en/documents/product-specifications/ipmi-v2-rev1-1-spec-errata-6-markup.pdf),
sections 9 and 27, Appendix C3). The SMS/OS timer is 120 seconds, action hard
reset, no pretimeout. Configuration and running state are read back. Each
20-second round checks the root's durable metadata and inode with uncached I/O.
BreenFS can defer a probe that timed out waiting for AHCI admission if the root
disk completed I/O during that probe. A blocked root check, repeated health or
transport failures, or a stalled feeder can let the timer expire. Readback
detects lost configuration after a BMC restart and rearms it.
Ordinary supervised boots do not arm KCS, retaining the driver’s silence/NMI capture;
the persistent target and explicit watchdog fault builds enable it. The
BMC's expiry flag is reported at startup. Before each rearm, serial records
the expiry flags, running bit, and remaining countdown in 100 ms ticks. An
SMS/OS expiry flag sets the `expired-before-rearm` tag. No interrupt or syscall
path feeds the timer.

`boot --inject watchdog-feeder-hang|watchdog-health-hang` builds a watchdog
fault-test kernel and stages its intent on a disposable RAM root. Its feeder
uses the same root check so the health-hang case exercises expiry during a
filesystem wedge. After its trigger the driver keeps capturing
for the 600-second SSH deadline, keeps the lease alive, and tells the manager to
choose current persistent on the next boot. It sends no recovery power command
or NMI during that observation. The server suite owns these boots and supplies
the authenticated SSH receipt; see [watchdog cases](../suites/README.md#watchdog-recovery).

## Deploying and running

### Choose the builder from this Mac

Run the caller command on this Mac, with `metal-run boot`'s arguments (omit `boot`):

```sh
scripts/metal/metal-boot-auto --mode suite --suite console
scripts/metal/metal-boot-auto --branch NAME --sha COMMIT --mode tests
scripts/metal/metal-boot-auto --build-here --mode suite --suite console
scripts/metal/metal-boot-auto --build-on-beast --mode tests
```

It reads the boot host's five-minute load average and the build container's
current CPU affinity over SSH. The default build limit is the number of CPUs
in that cpuset. A load strictly below the limit selects the existing host build;
at or above it selects the Mac's verified prebuilt path. Override the limit with
`BREENIX_METAL_BUILD_LOAD_LIMIT=NUMBER` (positive and finite). The forcing flags
select a side regardless of load. `--host HOST` overrides the default SSH alias;
`--tools-commit` configures the Mac build, which runs in a [build lane](../lanes.md).
Before building on the Mac, the command resolves `--tools-commit` (default
`HEAD`) and compares it with the boot host's deployed tools commit over SSH.
A mismatch refuses before compilation or upload and prints the deployed commit
for an explicit retry. An unreadable or invalid tools identity also refuses
before building. The ordinary host/service manifest checks still run at handoff.

The command prints one plain decision line, including the observed load on the
host path. If the probe fails, it selects this Mac and states a sanitized reason;
`--build-on-beast` still forces the host. The probe has a 15-second bound.
`buildChoice` in `run.json` and `metal-run.json` records the builder, load, CPU
count, limit, limit source, reason, probe error and observation time. Suite
retries retain that decision and reuse the uploaded payload. The Mac finishes
its build and upload before requesting the leased boot, so it may roam afterwards.

Direct `metal-run boot` on the host, with neither `--prebuilt` nor
`--build-on-host`, builds there as before. Vigil, its keeper and host suite callers
need no changes. The host does not dispatch work to, or require access to, this Mac.

### Build and upload on the Mac

Install Homebrew `e2fsprogs`, `llvm`, `nasm` and `make`, and rustup with the
checkout's pinned toolchain, `rust-src`, `llvm-tools-preview` and the
`x86_64-unknown-none` target. Python 3.11 or newer is required. The command checks
these prerequisites before compilation (see `prerequisites` in
`scripts/metal/metal-build-local`). <!-- claim-lint:ok: x86_64-unknown-none is a Rust target name. -->
The Rust library is the checkout's own
`rust-fork`, which a lane syncs to the commit's `rust-fork.toml`; a modified or
mismatched one is refused.

```sh
# Build and upload only. This neither launches a boot nor deploys tools.
scripts/lanes.py run --task 'R240 console' --commit origin/main -- \
    scripts/metal/metal-build-local --host HOST --mode suite --suite console
# Optional: --tools-commit COMMIT.
# Testing kernels use --mode tests; diagnostic features use --features FEATURE.
# --kernel-only builds a kernel without programs, for install-persistent --kernel-only.
```

The command builds the checkout that it runs in, which must be clean, beside that
checkout's last outputs. In a [build lane](../lanes.md) it compiles only what changed, with
the lane's number of jobs, and other lanes can build at the same time. It takes recipes
and EFI sources from `--tools-commit` (default `HEAD`).
The Mac's `gate-artifacts.py --metal` path builds userspace in that checkout;
it uses no Linux mount namespace or shared target pool. Native `mke2fs -d`
assembles the base ext2 image without root and verifies test-account ownership.
The staging hash helper is cross-compiled as a Linux x86-64 executable from the
same Breenix hash implementation, using raw Linux system calls and no host C library.

The output retains `build.json`, UEFI and ext2 images, stub, manager, staging hash
helper, definitions and (for tests) the BXTEST disk. `manifest.json` names the
kernel commit, tools commit, mode, profile, features, suite, compiler identities,
Rust library pin, builder platform, and SHA-256 and byte size
of each payload file, including build metadata and definitions. The command
prints an ID and build/upload wall times. SSH uploads to a private temporary
directory, publishing `~/.local/state/breenix-metal/prebuilt/ID` only after transfer
completes. Deployment and machine admission are separate commands.

For a later, separately authorized boot, take the documented branch-tools turn,
deploy that exact tools commit at an idle point, and use the same selection:

```sh
# On the boot host, after tools deployment:
python3 ~/.local/share/breenix-metal/metal-run boot --prebuilt ID --sha COMMIT --mode suite --suite console
# Direct host build (also the no-flag default):
python3 ~/.local/share/breenix-metal/metal-run boot --build-on-host --mode suite --suite console
```

The tools identities on the host and service must both match the manifest.
Refusals before launch are
recorded in `~/.local/state/breenix-metal/prebuilt-refusals.jsonl`.
The Mac resolves `--suite all` and named suite lists against payload
definitions; retries may select pending suites in their original order.
Root filesystem recipes and their helpers come from the payload commit.
Staging, final
boot-disk assembly, power, scoring and evidence after payload delivery use the
existing driver path. Branch owners take `branch-tools.lock` only when free,
write their lane, PR and time to its owner file, deploy with `--restart` only
while idle, and release the lock at each power-off, leaving their tools deployed.
Persistent sessions and installs follow the in-place update rule at the top of this page.

Uploads expire after seven days without successful verification; abandoned partial
uploads expire after one day, and a failed transfer removes its partial directory.
Publication and pruning share an upload lock. The Mac
keeps three output folders for up to seven days and removes folders that a killed
build left more than a day ago. Pruning runs on the next upload or Mac build; these are not
background services. Builder identity uses a platform label, not a private hostname.

The mode examples below describe boot-host operations. They build on the host
unless given a Mac `--prebuilt ID`; `--build-on-host` explicitly selects that default.

```
scripts/metal/metal-deploy HOST --create         # once: the service container, its limits, proxy and packages
scripts/metal/metal-deploy HOST [--restart]      # the tools, the unit, metal-run/metal-build and helpers on the host
metal-setup apply                                 # in the container, under the lease; then the read-back
```

The build container is made once on the boot host from the same image as the service container: `limits.cpu` set
to the shared CPUs (the service container's `METAL_CPUS`), `limits.cpu.priority=0`, a memory limit of 4 GiB per
build slot and `boot.autostart=true`. It needs build-essential, clang, llvm, curl, e2fsprogs, gdisk, git, make,
nasm, patch, pkg-config, python3 and xz-utils; rustup with the repository's pinned nightly and its components and
targets; a clone of the repository at `BUILD_REPO`; the Rust fork at `BUILD_RUST_FORK` with the pinned commit and its
`library/` submodules checked out; and an empty `BUILD_CACHE`.

On the boot host:

```
python3 ~/.local/share/breenix-metal/metal-run boot                      # origin/main's kernel as boot.efi
python3 ~/.local/share/breenix-metal/metal-run boot                      # physical-disk root by default
python3 ~/.local/share/breenix-metal/metal-run boot --mode shell
python3 ~/.local/share/breenix-metal/metal-run boot --mode suite --suite smoke
python3 ~/.local/share/breenix-metal/metal-run boot --mode suite --suite time
python3 ~/.local/share/breenix-metal/metal-run boot --mode tests        # the testing kernel, scored against docs/boot-path.json
python3 ~/.local/share/breenix-metal/metal-run boot --mode probe --disk install   # copy the RAM-disk root onto the disk
python3 ~/.local/share/breenix-metal/metal-run boot --mode probe --disk root      # boot from the disk the install wrote
python3 ~/.local/share/breenix-metal/metal-run boot --branch NAME        # a pushed branch (in-progress evidence)
python3 ~/.local/share/breenix-metal/metal-run boot --branch NAME --nmi  # NMI before power-off even when it finished
python3 ~/.local/share/breenix-metal/metal-run boot --payload hang       # metal-hang.efi
python3 ~/.local/share/breenix-metal/metal-run boot --payload none       # nothing staged
python3 ~/.local/share/breenix-metal/metal-run boot --payload none --inject forceoff-fail
python3 ~/.local/share/breenix-metal/metal-run boot --payload hang-img   # metal-hang.efi in a small RAM-disk image
python3 ~/.local/share/breenix-metal/metal-run boot --payload hang-iso [--serve-as boot.iso] \
    [--content-type application/octet-stream]                           # ... in a small El Torito ISO
python3 ~/.local/share/breenix-metal/metal-run boot --payload manager    # the boot manager in probe mode, over HTTP
python3 ~/.local/share/breenix-metal/metal-run install-persistent --branch NAME --sha SHA   # replace and verify the kernel
python3 ~/.local/share/breenix-metal/metal-run install-persistent --sha SHA --replace-usr   # replace /usr from the build
python3 ~/.local/share/breenix-metal/metal-run install-persistent --rollback                # swap the kernel slots
python3 ~/.local/share/breenix-metal/metal-run boot --persistent          # an operator session on the persistent install
python3 ~/.local/share/breenix-metal/metal-run boot --persistent --run 'CMD' [--run 'CMD' ...]   # log in over SOL, run, power off
python3 ~/.local/share/breenix-metal/metal-run boot --persistent --entry previous --verify  # the previous kernel, once
python3 ~/.local/share/breenix-metal/metal-run boot --inject fence-out-of-partition --branch NAME --sha SHA   # the fence fault
python3 ~/.local/share/breenix-metal/metal-run follow ID | stop ID | status
```

`--inject disk-before-mount` installs and verifies a fresh root, then fails firmware
loading by replacing the delivered bootloader with an invalid EFI image. No kernel
or filesystem mount runs; the next disk-root boot must use the retained ownership
record and install another fresh root.

`--inject forceoff-fail` makes the driver skip its own ForceOff and report it failed, which quarantines the lease
with the machine on; the reaper's retry then powers it off and lifts the quarantine. The default, shell and suite
modes deliver their boot targets as described under "Physical-disk userspace"; probe mode stages `probe`, and its storage
boots are described under "The disks".
Probe completion requires `PROBE DONE` and the measured kernel and fetch stages.

## Redaction

`scripts/metal/redact` masks IPv4 and IPv6 addresses, MAC addresses, the literal values in the site file (and the
host and path parts of its URLs), its identifier list (`REDACT_IDENTIFIERS`, plus the site's user and host names) and
private paths (home folders, `/root`, the boot store, the site folder, clone paths). Site literals match whole
tokens. Short non-identifying settings such as numeric account slots are kept; explicit identifiers and credentials
remain masked even when short. It is applied wherever text
leaves the private record: phone payloads, notifications, attempt rows and lines quoted in a pull request or issue.
`redact --list` prints the identifier list without the credential. The shared fixture is `redact-site.env`,
`redact-input.txt` and `redact-expected.txt` in `scripts/metal/fixtures/`: each category passes through the
redactor and the tests fail on a survivor; Vigil's redaction tests use the same files. claim-lint:ok: redaction
tests in `tests/metal_tools_test.py`.

## Measured

POST, from power-on to the firmware's image request, over L0's 11 boots that reached a request: 32.6 to 33.1 s on 9,
and 104.6 and 106.2 s on the 2 first power-ons after a settings job. These measurements had SATA disabled and
are historical. The AHCI re-timing below replaces the 212.4 s SATA-off budget; the historical intervals are
archived separately and do not contribute to the current budget.

Original SATA-off boots and delivery probes (retained as historical evidence):

| Row | Boot | Reached | Exit |
|---|---|---|---|
| Main's kernel as `boot.img` (origin/main 970f5174) | Built in a private clone (guard with the `x86` stand-in, userspace from the gate cache, production kernel in 88 s, no warnings), assembled as a 323 MB image read back component by component. The firmware sent a `HEAD` 32.8 s after power-on and no `GET`, and reported "Boot Failed" | delivery incomplete (HEAD only); row (a) now belongs to L3 under the delivery ruling | 2 |
| Delivery ladder (main's image failed delivery) | Six probes, `metal-hang.efi` in a 34 MB `.img` and in a 34 MB ISO (at the `.img` URI, behind a redirect, at an `.iso` URI, typed `application/octet-stream`, with byte ranges): `HEAD` only, then "Boot Failed", each time | delivery up to the request | 2 |
| No image staged | `HEAD` and `GET` answered 404 at 106 s; "No bootable devices" at 119 s; off 6.7 s after the decision | delivery up to the request | 2 |
| `metal-hang.efi` (bare EFI) | Fetched in 0.02 s with its sha256; its line on SOL at 33 s; 120 s of silence; the NMI reached the firmware's exception handler, not the payload; off 21.6 s after the NMI capture | the payload's own line | 124 |
| Driver killed (SIGKILL) 15 s into POST | The reaper saw the driver gone 9.2 s after the kill, read Off at 14.1 s and closed the record at 18.4 s | POST | 137, `ended-by: reaper` |
| Container restarted 10 s into POST | The machine service started 8.9 s after the restart, closed the record, read Off at 16.2 s, and reported ready (lease and image server) at 23.1 s; the URL refused connections until then | POST | 137, `ended-by: reconciliation` |
| Injected ForceOff failure | The lease quarantined with the machine on; a second boot 11 s later was refused (exit 75); the reaper's first retry, 74 s after the quarantine, read Off and lifted it | delivery up to the 404 | 2, then 75 |

### AHCI review reruns

`metal-setup apply` and the final read-back passed 30 of 30 rows with `EmbSata=AhciMode`, inventory-on-restart
Disabled and power Off. The controller, port and SSD observations are recorded in the private hardware recon.
Three firmware-request intervals with AHCI enabled replaced the archived SATA-off timing baseline. The resulting
budget is in `post-times.json` and `machine.json` in the private boot store. The scheduled storage entry belongs
to the stream-definition change, #1676; L0 documents the same ordering here without duplicating that file.

| Row | Review rerun result |
|---|---|
| (b) No image staged | Firmware HEAD/GET refused; delivery failure; power Off and lease released |
| (c) Bare EFI hang payload | Intact fetch and SOL marker; silence decision; NMI capture; ForceOff confirmed Off |
| (d) Driver SIGKILL during POST | Reaper confirmed Off and closed the record as capture-incomplete within the required 45 seconds |
| (e) Container restarted during POST | Reconciliation closed the record as capture-incomplete and confirmed Off before readiness; lease released |
| (f) Injected ForceOff failure | Lease quarantined; the next boot was refused specifically for quarantine; the reaper confirmed Off and lifted quarantine |

One initial signal command reported an auxiliary-process control error after killing the driver. Its record and
reaper recovery are retained privately; the explicit main-process signal rerun passed the same deadline and status
checks. Rows (b)–(f) are the approved L0 landing scope; row (a) is supplied by the delivery stub (#1681), below.

Marker resolution prefers a mode's explicit terminal stage, with kernel stages as the fallback for definitions
without one. Pipe-separated markers are literal alternatives; `match: line` requires the complete cleaned serial
line. Host tests cover this contract, the driver's deadline phases, HTTP accounting, reset detection, serial reads
that finish mid-buffer, cancellation and the recovery paths.

### Delivery stub and first light

The firmware has no RAM disk protocol (`LocateProtocol` answers not found), so on every stub boot so far the stub
installed its own read-only block device; the firmware's partition and FAT drivers bound to it, and the stub found
one file system, the boot disk's ESP. claim-lint:ok: 3 of 3 stub boots in the table below.

| Row | Boot | Reached | Exit |
|---|---|---|---|
| (a) Main's kernel through the stub (origin/main 6e3fcda8) | The image request 35.1 s after power-on; `boot.efi` (35.7 MB, the disk without a RAM disk) sent in 0.52 s with its sha256; the stub's first line at 35.9 s, the bootloader at 36.5 s, its handoff at 37.5 s. Main's kernel then printed only its COM1 lines (the PCI census, the clock, a timer-scale check) with its log on COM2, so the driver stopped it after 120 s of silence | delivery | 124 |
| `first-light` (this lane, before the final-marker fix) | 11 of 11 `first-light` stages, kernel entry 35.1 s after power-on and idle 5.5 s later; the boot ran on to the mode deadline because the default mode's final marker was then a stub milestone's | `first-light` | 1 |
| `first-light` with `--ramdisk` (this lane's kernel and tools) | `boot.efi` (308 MB, carrying the 256 MB ext2 root) sent in 5.39 s; the bootloader printed `Loaded ramdisk`; kernel entry 40.1 s after power-on, `[metal] kernel idle` 5.4 s later, where the driver ended the boot | `first-light` | 0 |

On this firmware the console rule takes its UART from the SPCR (`[console] uart 0x3f8 source=spcr`), and the
firmware hands over the local APIC enabled in x2APIC mode at the architectural base
(`[apic] handoff base=0xfee00000 mode=x2apic`). The scheduler tick runs under the 8259 and PIT fallback at 200 Hz.

**Log volume.** From `Kernel entry point reached` to `[metal] kernel idle` the production kernel writes 379 log
lines, 28,952 bytes on the wire with CR LF line ends: 2.51 s of the UART at 115200 baud, within the 5.3 s from entry
to idle. That is within the few seconds the plan allows, so the console has no quiet level. After idle it
writes nothing by itself: the dispatch census reads its ledger once a second, keeps the reading in memory
(`DISPATCH_STRANDED` in `/proc/trace/counters`), and writes a line when a thread has stayed stranded for 15 readings
or when such a thread runs after all. claim-lint:ok: measured on the `--ramdisk` first-light boot above.


## First-light review repairs

The shared console queues complete ring lines without waiting on the UART under the log ring or printer
role. The queue holds a maximum ring line plus its leading CR LF and final CR; ring bytes already include
backspace/delete expansion and are copied without expanding them again. Queue pressure drains one ready byte
between retries. Panic flushing follows the same writer lead and CR LF path. The additional queue storage is
49,155 bytes per kernel, with no heap allocation.

The console and APIC handoff lines precede the serial-initialized line, in the metal definition's order.
The metal idle marker is emitted only without fw_cfg. Read-only MCFG inventory reports the firmware's ECAM
allocations without mapping or using them. Those historical first-light boots used RAM-disk roots; main-path boots now use the physical disk.

HTTP events retain the server's observation time, serial events retain the capture read's arrival time,
and power-on uses the machine queue's dispatch time. Polling latency does not change these timestamps.
Build staging replaces old inputs and copies only the stub's source, manifests, toolchain and tracked lockfile.
The ARM64 runner prints its source commit and dirty state before building.

## Linux platform census

`metal-linux` builds a pinned Linux 6.12.1 EFI-stub kernel with its initramfs embedded. It is a measuring
instrument under the ground-truth ruling, not a driver reference or a Breenix boot. Its source archive is pinned
by the SHA-256 published in kernel.org's `v6.x/sha256sums.asc`. Build it on a low-priority Linux host restricted to
shared CPUs, outside the gate VM, with a small memory ceiling. Dependencies: gcc, make, flex, bison, bc,
libelf-dev, libssl-dev, and xz-utils, with static glibc for the two C programs. Export `CARGO_BUILD_JOBS=4`; the recipe permits one or two
compiler jobs (one by default) and runs compilation at nice 15. The artifact directory must be outside the public checkout.

```sh
scripts/metal/metal-linux "$PRIVATE_BUILD_DIRECTORY" --jobs 1
```

The recipe starts from `tinyconfig`, disables modules, networking, block devices, ATA, SCSI, NVMe and USB, and
checks the resolved configuration before compiling and again before staging. CPU hotplug remains enabled
as required by this Linux version with SMP; it does not enable device drivers. The forced console is `ttyS0` at 115200 baud. The initramfs
contains two static C programs of our own: the census init and a small raw CPUID reader. It mounts proc, sysfs and devtmpfs in RAM;
no disk root or network connection is used. Readback of a bound PCI network, storage or USB-controller driver
fails the census. Linux's interrupt-controller initialization means this census cannot establish firmware's APIC
handoff mode; that observation belongs to Breenix first light.

Copy `metal-linux.efi`, `config` and `build.json` to a private directory on the boot host. After deploying the tools,
start through the existing driver and machine lease:

```sh
metal-run boot --payload linux --linux-directory "$PRIVATE_PAYLOAD_DIRECTORY" --no-wait
```

The driver verifies the staged EFI's size and SHA-256 against `build.json`, retains the build manifest and kernel
configuration in the private boot record, serves it as `application/efi`, and uses the existing console, pre-flight,
deadline, reaper and power-off paths. The record kind is `platform-census`, separate from Breenix milestone evidence.

`metal-linux-init.c` emits ACPI table bytes, firmware memory-map entries, PCI configuration and resource files,
CPU flags and raw CPUID leaves, the physical map and interrupt listing, and the kernel log with a separate
ACPI/APIC/CPU/timer selection. A file has a `FILE name size sha256` header, `BEGIN name`, base64 bytes and `END name`.
`census/manifest` lists the preceding files. Completion requires `metal-linux-files-done` followed by the exact
line `metal-linux-ok`. `metal_census.py` checks framing, paths, sizes, hashes, the final manifest and required
observations before the driver accepts completion. Unexpected text inside the census fails validation.

After successful power-off with a complete capture, the driver reassembles `platform-facts/` in the private boot
record. To copy the facts from an archived record to a new private evidence directory:

```sh
scripts/metal/metal-linux-extract "$PRIVATE_BOOT_RECORD" "$PRIVATE_EVIDENCE_DIRECTORY"
```

Extraction requires `ended`, exit 0 and no console-gap event. Raw captures, inventory, payloads, configuration,
build logs and the platform-facts report remain private. The public repository contains only the recipe,
protocol tooling, documentation and synthetic tests.

## A stock live Linux

Comparing Breenix with Linux on this machine needs a released distribution that holds the lease like any other
boot. `--payload linux-live` is that mode. `metal-linux-live` prepares its directory from an unmodified live-server
ISO and the release's `SHA256SUMS` (check the signature on that file first):

```sh
scripts/metal/metal-linux-live "$ISO" "$SHA256SUMS" "$PRIVATE_PAYLOAD_DIRECTORY" --stub metal-efi-stub.efi \
  --iso-url "$ISO_URL" --seed-url "$SEED_URL"
metal-run boot --payload linux-live --linux-directory "$PRIVATE_PAYLOAD_DIRECTORY" --no-wait
```

The directory holds the ISO's own signed loader, kernel and initrd, the delivery stub, and one new file, the
loader's menu. The driver checks each file against `build.json`, keeps that manifest in the boot record as
`linux-build.json`, appends the boot files to the stub and serves the result through the firmware's HTTP boot, like
the other payloads. The distribution's initrd then fetches the ISO from `--iso-url` into RAM and takes its accounts
from the cloud-init seed at `--seed-url`. Both are plain HTTP on the private network, so a seed holds a public key
and no secret. Remote virtual media is not used: it needs a controller licence this machine does not have.
The menu passes `rootfstype=ramfs`, because the default RAM root is a tmpfs capped at half of memory: on
2026-12-15 a 3.8 GiB ISO ran out of room there and fitted without the cap, leaving 3.2 GiB of 7.6 GiB available.

The menu keeps the disks out of reach: it blacklists the SATA, SAS, RAID, NVMe, MMC and USB storage drivers, so Linux
has no block device for them. Read back `/proc/partitions`, `/proc/mounts` and `/proc/swaps` in each session before
using it. A measurement that needs a file system uses one in RAM.

Match the clocks before comparing. Breenix runs this machine at its base clock, while Ubuntu's default `powersave`
governor leaves samples of a few milliseconds well below it: on 2026-12-15 the same AES code ran at 286 MB/s, and
fork-exec took 0.72 ms per child, against 949 MB/s and 0.14 ms with `performance`. Set
`/sys/devices/system/cpu/cpu*/cpufreq/scaling_governor` to `performance` in each session, read it back, and check that
the user-space compute rows agree between the two systems. claim-lint:ok: #3769 records the paired readings.

The boot is a session: it is unscored, is not Breenix evidence, and ends at a power-off (`poweroff` in the guest),
at `metal-run stop`, at a Linux panic, or at the four-hour session ceiling. It prints no input clock, so console
silence does not end it once Linux has started. Before that the usual delivery deadlines apply.

## Interrupts and SMP on the machine

Measured on boots of `metal-bring-up/interrupts-smp` (in-progress evidence, not main's code), in the default mode
with the RAM-disk image. `20261017T063006Z-metal` (2aa11ef9) and `20261017T064333Z-metal` (d4276fd7) both ended
with exit 0 at the `smp` milestone's last stage, clean production builds with intact payloads and no console gaps:
`first-light` 11 of 11, `interrupts-time` 4 of 4, `smp` 3 of 3. claim-lint:ok: 2 of 2 boots, scored with each
boot's own definition copy.

Hardware-specific ACPI signatures, register values, TSC rates, processor identities and interrupt topology
remain in private evidence. The boots above exercised the ACPI census, clock cross-checks, processor bring-up,
per-CPU tick windows and external NMI reporting. The external NMI reached the boot CPU only; delivery to the other CPUs remains unmeasured. Historical tick-arrival measurements used overlapping pinned windows;
subsequent review tightens the upper bound and staggers those windows, requiring fresh boot evidence.

### Storage evidence and boot shapes

Each metal milestone declares `bootShapes`: `ramdisk`, `install` or `disk-root`.
Optional `bootModes` further limits measurement to the listed modes; without it the mode is unrestricted.
`fb-console` lists `default`, `shell` and `console`, whose console keeps the screen. Suite and probe programs
can take the display, so those modes neither wait for nor score `fb-console`. Its four stages remain required
where it applies.
The driver and retained `milestone-verdict.json` score only milestones that the boot's shape and mode can measure.
An install measures the RAM-disk root and disk copy; a disk-root boot measures the installed filesystem.
Missing stages of a measured milestone still fail the boot. The RAM-disk root contract remains three stages.

A disk-root boot installs a fresh staged root before kernel entry.
The driver rejects an install size or digest mismatch and a root record that differs from that verified install.
A reinstall invalidates and flushes the previous root record before replacing data, then writes the new record last.
Physical boots keep the global write refusal, granting only the selected backend device permission to write;
other discovered disks and the index-based home mount retain that refusal.

The build-lane integration of storage merge `a466be23` was measured at `cad77796`, after merging that main
into the lane. Both probe boots ended with exit 0, complete captures and power off, scored with their retained
definitions. claim-lint:ok: 2 of 2 retained boot records and milestone-verdict.json files.

| Boot | Shape | sata-ahci | disk-io | disk-filesystem |
|---|---|---|---|---|
| `20261017T211521Z-metal` | install | 3/3 | 3/3 | unmeasured |
| `20261017T212823Z-metal` | disk-root | 3/3 | unmeasured | 5/5 |

Both builds acquired `metal-build` with zero wait. The install built userspace once; the root boot reused that
entry. The root record identified the install boot above. The later conflict-free main integration `4f5e0540`
brought in thread retention changes; these storage measurements describe `cad77796`, not that later kernel.
claim-lint:ok: 2 of 2 retained host build logs report acquired metal-build waited=0.0s and record userspace cache provenance.

For the scoped console host checks, put e2fsprogs `debugfs` and `mke2fs` on `PATH`, compile
`scripts/metal/sha512-crypt.rs` with `rustc --edition=2021 -O` to a temporary helper, then set
`CONSOLE_HASH_HELPER` to that helper and run `python3 tests/metal_console_test.py`.


## xHCI recovery fault boots

A recovery exercise uses `--mode console --input sol --inject xhci-reset-device`
or `--inject xhci-short-read` through `metal-run boot`, with the target branch.
It requires a RAM-disk image and cannot be combined with a session or a disk action. The boot record is `fault-test`, evidence-ineligible;
the milestone scorer refuses it and no milestone verdict is written.
The boot still uses the machine lease, normal capture and power-off cleanup.

The exercise is compiled only into fault-test kernels. For an xHCI fault boot
`metal-run` asks `metal-build` for `--features xhci_fault_inject`, and
`build.json` records profile `fault-test` with that feature; any other boot
gets the production kernel (profile `production`, no features). The driver
refuses an xHCI fault boot whose build is not the fault-test kernel, and any
other boot whose build is. A production kernel therefore has no code that reads
`/etc/breenix/xhci-fault`, so no file on a root disk can start the exercise.
`scripts/check-xhci-fault-production-clean.sh` (run by
`tests/xhci_fault_production_clean.rs`) builds the metal kernel as `metal-build`
does and fails on any symbol from the exercise's module or any `xhci-fault`
bytes in the UEFI image. Its anti-vacuity mode requires a fault-test build to
redden both checks.

A fault-test kernel reads the staged `xhci-fault` intent when console startup
asks it to run. An ordinary boot replaces that file with an empty, disarmed
intent. An unreadable or malformed intent is reported as
`[xhci-fault] request unusable` and the console starts without an exercise.
Reset-device injects a configuration failure after the real configuration
requests complete on two attach attempts. Each refusal takes the ordinary
slot reclamation and device reset/re-enumeration path; the attach after the
second reset succeeds. The reset budget stays two and the EP0 attempt budget
stays three. `recovery::reset_while_refused` holds the reset loop, and the host
tests in `tests/xhci_recovery.rs` run it to show a third reset is refused.
The driver injects the refusal itself because a keyboard can accept an invalid
configuration value, making that on-wire stimulus unsuitable as a deterministic fault.
Short-read requests 19 bytes of the 18-byte device descriptor once, waits for
the real Short Packet and Status completions, then resends for 18 bytes.
A Status stage that fails after a short read is that attempt's outcome: a
halting code (including a transaction error) is recovered and the request sent
again within the three attempts, and the Status completion, not the short read,
is reported once the attempts are used up (xHCI 1.2 4.10.1, 4.10.2, 4.8.3 and 4.6.8).

HID Set_Idle requests periodic reports during the exercise. The exercise reads
the event ring only after the MSI handler has published work, as the rest of the
driver does, so a PASS also shows interrupt delivery; the PASS line counts the
interrupts taken during the exercise. The short-read check requires the
interrupt-IN completion to have been queued during the EP0 waits, before any
further event-ring read: a periodic report completes within the 50 ms resend
delay. Both exercises require a valid report decoded and the next input TD
queued, then restore change-only reports. These unchanged reports exercise
delivery without manufacturing key presses or claiming a human login. A distinct
`[xhci-fault] <path> PASS:` line ends the boot only after those checks succeed.

Source authority: [USB 2.0](https://www.usb.org/document-library/usb-20-specification)
9.4.3, 9.4.7 and 9.6.1, [HID 1.11](https://www.usb.org/sites/default/files/hid1_11.pdf)
7.2.4, and [xHCI 1.2](https://www.intel.com/content/dam/www/public/us/en/documents/technical-specifications/extensible-host-controler-interface-usb-xhci.pdf)
4.6.8, 4.8.3, 4.10.1 and 4.10.2. No other implementation is a reference.

### Recovery validation

The sanitized serial excerpts below show the two fault PASS results reported
for commit `057cafee`: reset-device reports two refusals and 46 interrupts;
short-read reports code 13, a resend and 5 interrupts. Both PASS lines report
an input report decoded and requeued.

These excerpts do not independently establish build profiles, process exit
statuses, capture completeness, power-off state or ordinary-console milestone
totals. No sanitized manifests or verdict artifacts are supplied here, so those
claims are not part of this public evidence. Raw captures remain private.

Sanitized serial excerpts from the fault captures:

```text
20261018T173538Z-metal:
[usb] port 2: resetting the device (2 of 2)
[usb] boot keyboard attached: ... ep0-retries=0 device-resets=2
[xhci-fault] reset-device PASS: refusals=2 shorts=0 interrupts=46 input-report-decoded-and-requeued
20261018T174648Z-metal:
[usb] slot 1: EP0 request 0x0012000001000680 completed with code=13 on attempt 1; sending it again
[xhci-fault] short-read PASS: refusals=0 shorts=1 interrupts=5 input-report-decoded-and-requeued
```

The logged request is the exercise's 18-byte setup packet; the injected
attempt sends the same request with a 19-byte length.

A Status stage failing after a short read did not occur on these boots;
that path is covered by the host tests in `tests/xhci_recovery.rs`, which also
drive the reset loop to its refused third reset.


Review safety limits for persistent upgrades: the ESP reserves capacity for three bounded kernel slots plus
manager files and FAT metadata; an oversized slot is refused before an install request is written. Slot actions
carry a durable intent and phase markers, recovered before startup reads the slot notes. An installed manager
with an unreadable configuration tries its existing slots and then returns to firmware with the watchdog armed.

The earlier populated-system refusal is replaced by the [generation protocol](#install-and-upgrade): the installer
publishes a new tree beside the current one, and the kernel slot selects its matching tree by install ID. Existing
flat paths, shared data directories and published generations are retained for rollback. The protocol's hardware
validation remains deferred until after review (#2114).

### Prepared native panic capture

The diagnostic command `metal-run boot --branch BRANCH --gt710-category panic`
selects `capture_panic_oracle` and the `gpu-panic` build profile on an automated
probe boot. This feature is excluded from production console/GPU suite builds.
The oracle starts the native core through the existing admission worker, waits
up to 180 seconds for handoff and preparation, then deliberately panics while
holding the normal core and screen locks. It retains the serial panic capture
whether or not GPU output succeeds. The driver retains its ordinary fatal
exit status; this diagnostic does not become a successful suite boot.

Check the stopped serial with `python3 scripts/check-gpu-panic.py --native
SERIAL`. The `presentation/panic` host case requires the PANIC record, bound
panic target, complementary readbacks, exact diagnostics, firmware_writes=0
and no LOCKUP. A timeout is a failed check. For cumulative presentation scoring,
retain this boot under `panic-producer/` beside the production console capture
and its `resources-producer/` GPU companion; `record_resources_capture` with
category `presentation` checks their separate identities and build/tools commit.
