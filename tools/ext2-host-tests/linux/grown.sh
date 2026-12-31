#!/bin/sh
# Disks that a Linux made larger while they were mounted, and then filled. Run as root on
# a Linux with loop devices and e2fsprogs:
#
#     grown.sh FOLDER
#
# FOLDER gets NAME.tar for each, which has NAME.img with its holes. `linux_grown` in
# ../src reads and writes them. The largest has 20 GB, of which most are holes.
set -e
folder=$1 top=/tmp/grown-disk
mkdir -p "$folder" $top

# NAME SIZE NEW-SIZE PART [OPTION...]: files of PART bytes, which are only reserved, and
# small ones with bytes, until it is full. None if PART is 0.
grow() {
    name=$1 size=$2 new=$3 part=$4; shift 4
    image="$folder/$name.img"
    truncate -s "$size" "$image"
    mkfs.ext4 -q -F "$@" "$image"
    truncate -s "$new" "$image"
    loop=$(losetup -f --show "$image")
    mount "$loop" $top
    resize2fs "$loop"
    number=0
    while [ "$part" != 0 ] && fallocate -l "$part" "$top/large $number" 2>/dev/null; do
        byte=$(printf '\\%03o' $((number % 251 + 1)))
        head -c 9000 /dev/zero | LC_ALL=C tr '\0' "$byte" > "$top/small $number" || break
        number=$((number + 1))
    done
    umount $top
    losetup -d "$loop"
    e2fsck -fn "$image"
    dumpe2fs -h "$image" 2>/dev/null | grep "First meta block group"
    tar -S -cf "$folder/$name.tar" -C "$folder" "$name.img"
    rm "$image"
}

grow small 4M 14M 100000 -b 1024 -g 256 -N 256 -O ^resize_inode
grow empty 4M 14M 0 -b 1024 -g 256 -N 256 -O ^resize_inode
# The room for more descriptors is used first.
grow room 4M 64M 100000 -b 1024 -g 256 -N 256 -E resize=6000
grow large 8G 20G 125829120 -O ^resize_inode
