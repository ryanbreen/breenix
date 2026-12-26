# Sound

A machine with a virtio sound device has `/dev/sound`. A program writes samples to it and hears them within
a few hundredths of a second, together with every other program that plays. It works on ARM64 QEMU. The
other machines have no driver for a sound device, so they have no `/dev/sound`, and the console's tone
requests fail there with ENOTTY.

## Play samples

```rust
use libbreenix::audio::Output;

let output = Output::open()?;      // open_nonblocking() for a thread that also draws
output.write(&samples)?;           // i16, left and right in turn, 48,000 of each a second
output.tone(660, 60)?;             // a soft tone, 660 Hz for 60 ms, along with the samples
output.drain()?;                   // wait for the end
```

| Call | What it does |
| --- | --- |
| `open` | Makes a voice of its own. EACCES unless the caller is root or owns the seat (`/dev/seat0`), EBUSY when 32 are open, ENOENT without a sound device |
| `write` | Queues whole frames of 4 bytes, and waits for room. With `O_NONBLOCK` it takes what fits, or fails with EAGAIN. EINVAL for a part of a frame, EPERM once the seat has another owner |
| `poll` | `POLLOUT` when there is room |
| `fsync` | Waits until all that was written has gone to the device |
| `ioctl` | `KIOCSOUND` and `KDMKTONE`, as on a console ([contract.md](../console/contract.md), section 4.1) |
| `close` | Ends the voice. What it had not played is dropped, so call `fsync` first to hear the end |

A voice holds 768 frames, which is 16 ms. A program that keeps it full is heard that much later, but may be
late by as much without a gap. A live program keeps less in it, and adds a sound to what it is about to
write. A killed program's voice ends with its last descriptor. [Gus Kit](../gui/guskit-sounds.md) is an example: a
thread of its own writes 2.7 ms at a time, so the window never waits.

`tones` plays a scale, and `tones 440 1000` one tone.

## Tones on a console

`KIOCSOUND` and `KDMKTONE` have the interface of ioctl_console(2). `beep -e /dev/tty0` plays through them on
a console, and `beep -e /dev/sound` in the desktop's terminal. A tone is soft (23 dB below full scale), and
rises and falls over 5 ms, so it does not click.

The desktop terminal answers a BEL with 60 ms of 660 Hz, at most four times a second. The text console
stays silent.

## How it works

`kernel/src/sound/` has one kernel thread that owns the device. While anything sounds, it adds the voices, 256
frames (5.3 ms) at a time, and keeps two such periods in the device. A program only touches its own voice,
so it cannot hold up the device, another program, or a window. A request that gets no answer has only that
thread waiting for it, for two seconds at most. The thread then resets the device without asking it anything
else, because until the reset the device can still use the memory of the request.

After a sound the thread sends 16 ms of silence, which pushes the sound's end out of the host's buffers, and
then nothing. The next sound has no silence to wait behind. After a second it stops the stream and sleeps
until something plays, and the host's sound hardware can sleep too.

When the device takes nothing for 250 ms, because the host has no sound output, the thread lets the sound
pass at its own pace and tries again five seconds later. Programs notice nothing.

`tests/sound_mixer.rs` runs the queue, the sum, and the tones on a host, and `tests/bterm_bell.rs` the terminal's
bell.

## The host

`scripts/qemu-arm64.py`, which every ARM64 launcher uses, gives a machine with a window on a Mac the sound
device, playing through `coreaudio`. The bundle has that backend since b11
([qemu-gl.md](../gui/qemu-gl.md)). A QEMU without it starts as before, and that machine has no `/dev/sound`.

`BREENIX_QEMU_AUDIO` names another backend, for a machine without a window too:

```sh
BREENIX_QEMU_AUDIO=none scripts/devvm.sh start                    # silent
BREENIX_QEMU_AUDIO=wav,path=/tmp/sound.wav scripts/devvm.sh start   # into a file
```

Suite boots use `none` unless it names something else. The device has only an output stream, so macOS does not ask
for the microphone.
