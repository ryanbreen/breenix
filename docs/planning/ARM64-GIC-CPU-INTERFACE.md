# ARM64 GIC CPU-interface diagnostics (#3378)

The ARM64 GIC driver reads the distributor's `GICD_PIDR2` architecture field,
applies any firmware-provided version override, and publishes the selected
version before CPU-interface setup. The idle loop added unconditional
`ICC_PMR_EL1` and `ICC_IGRPEN1_EL1` reads in `8814a6acf`. Issue #3378 records
the first read trapping with EC 0 on a machine with a GICv2 CPU interface.
The timer boot dump and AHCI interrupt and timeout diagnostics also issued
ICC reads directly.

Expose a read-only CPU interface from the GIC driver for versions 3 and 4.
Keep the Group 0 enable read behind the driver's `GICD_CTLR.DS` check.
Have idle, timer and AHCI use this interface for their existing diagnostics.

Of the two GICv2 behaviors suggested in the issue, skip the ICC samples
because they describe the system-register interface and a GICC fallback
would introduce diagnostic MMIO in the idle loop and AHCI ISR.

The host check scans kernel source for `mrs` and `msr` accessing an ICC
EL1 register by name or by architectural encoding. The workflow boot
gate supplies execution evidence for the final head.

Register reference. [Arm GIC Architecture Specification, IHI 0069E, §9.2](https://documentation-service.arm.com/static/6012f19b4ccc190e5e681252).
