# x86-64 execution policy

x86-64 evidence comes from x86-metal, the [metal boot loop](metal/README.md), through `scripts/metal/metal-run`.
x86 hardware-profile milestones remain defined but are not measured.

The old x86 QEMU launchers refuse to boot unless the operator sets `BREENIX_ALLOW_X86_QEMU=1`, and such a run
measures nothing.

`scripts/cloud/run-qemu` is for one purpose: the disk of a [cloud machine](cloud/google-compute-engine.md), which has
no hardware of ours to run on. It measures nothing either.

Stop only processes started by the current run, by the recorded PID. Do not use
`pkill`, `killall`, or a kill by process name or pattern.
