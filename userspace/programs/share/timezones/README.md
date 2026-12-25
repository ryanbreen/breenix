# Time zone data

The files here are the IANA time zone database's data, in the public domain, unchanged from
its release:

- Version: 2026f, from <https://data.iana.org/time-zones/releases/tzdata2026f.tar.gz>
- SHA-256 of that archive: `01b4a91cec5167ed48c11e8ab78f2048cead78ce94b0cafcad0ae8c5a3044d3d`

`scripts/time-zones.sh` compiles them with Wonderland's `zic` into the `/usr/share/zoneinfo` of
an image and of `bdev sync-userland`. For a new release, replace the files with those of the
same names in the new archive, and change the version and the checksum above.
