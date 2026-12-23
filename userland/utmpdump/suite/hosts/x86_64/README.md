# x86-64 records

utmp(5) records are 400 bytes on ARM64 and 384 on x86-64, where the session and the time
are 32-bit fields. The shared golden of `reverse` was captured on ARM64. `reverse.out` is
the same case captured with `bcapture --linux` from the linux/amd64 platform of the pinned
Debian base, `debian@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e`,
with util-linux 2.38.1-5+deb12u3. Its stderr and status equal the shared golden's.
