# Build lanes

Cargo compiles only what changed when it finds the last build's outputs beside the same sources.
Six permanent folders, the lanes, keep those outputs. Build in a lane, not in a new checkout.

```sh
scripts/lanes.py run --task 'review of the pager' --branch userland/pager -- \
    userspace/programs/build.sh --arch aarch64 -p less -p more
scripts/lanes.py run --task 'dev VM upgrade' --commit origin/main -- scripts/devvm.sh upgrade --sha HEAD
scripts/lanes.py status
```

`run` locks the first free lane, moves it with `git switch`, syncs the pinned Rust library, and
runs the command there. When the six are taken, it tries again five seconds later. The lock ends
when the command does, even if `run` itself was killed. If it was killed while it prepared the
lane, the lock ends when that step does.

A VM upgrade or an R240 flash is one lane command that compiles and then builds the image, because a
second command can get another lane that has to compile everything again.

- `--branch` puts the lane on that branch, and leaves the branch free when the command ends. git
  refuses a branch that another checkout has; use `--commit` for it.
- `--commit` puts the lane at a commit with no branch. A commit made there needs a branch of its own.
- `run` passes over a lane with uncommitted or untracked files and names its folder. It does
  not clean them. Commit the work there, or remove it, to bring the lane back.

`run` also moves `build/wonderland`, the lane's checkout of Wonderland, to Wonderland's main branch, or
to the branch, commit, or path that `--wonderland` names. Only the files that differ get new times, so
Cargo compiles only the commands they reach. `scripts/lanes.py wonderland [NAME]` does it in another
checkout. Wonderland is the repository beside the main checkout, or the one `WONDERLAND` names.

[Gus Kit](https://github.com/ryanbreen/guskit) works the same way: `build/guskit`, `--guskit`,
`scripts/lanes.py guskit [NAME]`, and `GUSKIT`.

So does [BreenGL](https://github.com/ryanbreen/breengel), whose libraries the links of `libs/` lead to: `build/breengel`, `--breengel`,
`scripts/lanes.py breengel [NAME]`, and `BREENGEL`. Without a name it is the commit that `breengel.toml` names, and not main, because
the kernel checks drawing commands with it too. If the repository beside the main checkout does not have that commit yet, it comes from the
network.

To try a change of BreenGL, edit `build/breengel`, or put another commit there by its name. The builds go on with it and say so, and
the version of a kernel then ends with `-dirty`. What makes a payload, an image, the SDK, or a sync for a commit refuses changes, and all
but `bdev sync-userland --breengel`, whose record names both commits, refuse another commit. `scripts/lanes.py named` is what they
all ask: it fails, and says why, unless `build/breengel` is the commit that `breengel.toml` names, without changes. After a pull that
changes that file, a build outside a lane puts the new commit there by itself. A lane passes over a folder whose `build/breengel` has changes, as
it does for Breenix's own.

The programs bcrypt-pbkdf and yescrypt-hash have repositories of their own. `bcrypt-pbkdf.toml` names the
commit to build, and a build of all programs, or of that one, puts it in `build/bcrypt-pbkdf`
(`scripts/lanes.py bcrypt-pbkdf`), from a clone beside the main checkout if there is one. `yescrypt-hash.toml`,
`build/yescrypt-hash`, and `scripts/lanes.py yescrypt-hash` are the same for the other.
The build stops if that folder has changes that are not in the commit.

A new kernel needs no programs: `scripts/devvm.sh kernel` builds the dev VM's
([dev-vm.md](dev-vm.md#change-the-kernel)), and `scripts/metal/metal-build-local --kernel-only`
builds the R240's ([metal/README.md](metal/README.md#kernel-flash-and-usr-replacement)).

A change under review needs only the packages in its diff: name each with `-p`. Build the whole
userland to install a system, or after a change to a library that everything uses. A change to
libbreenix, the C library, the Rust fork, or the toolchain recompiles everything once in each lane.

The lanes are in `~/Library/Caches/breenix-lanes`, or in `BREENIX_LANES_DIR`. `status.json` there is
replaced as a whole at each change:

```json
{"lanes": [{"lane": 1, "task": "review of the pager", "branch": "userland/pager", "since": "2026-12-23T01:40:00+00:00"},
           {"lane": 2, "task": null, "branch": null, "since": null}],
 "waiting": [{"task": "dev VM upgrade", "since": "2026-12-23T01:41:10+00:00", "pid": 4242}]}
```

A lane with a null task is idle, and `since` says since when. It is null if the lane has not been
used. A null branch beside a task means `--commit`. A task that was killed can leave its
entry until the next change. `lanes.py status` corrects the file, then prints it.
