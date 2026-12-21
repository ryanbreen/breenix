# Account staging

`stage-greeter.py SOURCE.img OUTPUT.img` copies an ext2 root image and removes the greeter's rows
from the copy's live `/etc/passwd`, `/etc/group`, and `/etc/shadow`, keeping them in
`/usr/share/factory/etc`; boot the copy for the users suite's `--case password-groundwork`, and the
scorer requires init's `[etc-reconcile] restored factory account rows:` line naming the greeter in each file.
It needs Docker and runs e2fsprogs' debugfs in an Alpine container. It reads the source image and writes only the copy.
