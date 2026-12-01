# QEMU SMB isolation under DEV-138(4a)

Attempt 0 refused admission because the boot host's QEMU helper locked the
metal state and refused whenever the R240's persistent lease existed. The
helper also stopped or started the Samba service used by metal. DEV-1 keeps
the persistent R240 session up during ordinary development.

1. Check the production admission command with a persistent metal lease and
   a competing QEMU lock in a deterministic host fixture.
2. Install a dedicated Incus instance from an Ubuntu 24.04 container image. Give
   it its own Samba account database, share directories, loopback proxy and
   lease. Seed the Gus Kit read-only checkerboard with the bytes the guest
   already checks and provide the four shares used by the two suites.
3. Acquire the QEMU instance's lease before launching the guarded child.
   Keep it through shutdown and recovery. Point the SSH forward at the same
   instance and keep using the existing private VM site for credentials.
4. With the persistent R240 lease present, exercise QEMU admission and one
   stop/start. Compare the metal Samba service start timestamp and the
   modification times of the metal Samba state and share trees around the
   operation.

The QEMU lease is the flock on a persistent lock file because there is no
physical-machine ownership record to reap after the SSH connection ends.
The installer uses the Incus Ubuntu 24.04 image alias because the configured
metal image fingerprint has aged out of the boot host's image cache.
The boot host's private SMB hostname, port and instance settings still
belong to metal. QEMU's loopback proxy gives service control and guest
forwarding one fixed destination.
