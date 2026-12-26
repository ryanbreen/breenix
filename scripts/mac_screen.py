"""The resolution at which a QEMU window fills a Mac's screen."""
import json
import subprocess

# QEMU opens its window on the first screen, the one with the menu bar, and centers it in the
# visible frame: what the menu bar and the Dock leave. 7 is a titled window with a close and a
# minimize button, QEMU's own style, whose title bar takes its height from the frame.
SCRIPT = '''
ObjC.import('AppKit');
const screen = $.NSScreen.screens.objectAtIndex(0);
const content = $.NSWindow.contentRectForFrameRectStyleMask(screen.visibleFrame, 7).size;
JSON.stringify([content.width, content.height, screen.backingScaleFactor]);
'''


def resolution(width, height, scale):
    """WIDTHxHEIGHT@SCALE for a guest that has a pixel for each of the screen's in an area of that many points.

    None for a scale that Breenix does not draw at, or an area too small for its desktop."""
    if scale not in (1, 2) or width < 640 or height < 480:
        return None
    return f'{int(width) * int(scale)}x{int(height) * int(scale)}@{int(scale)}'


def window_resolution():
    """The resolution for this Mac's screen now, or None if it cannot be read, as in a login over SSH."""
    try:
        read = subprocess.run(['/usr/bin/osascript', '-l', 'JavaScript', '-e', SCRIPT], check=True,
                              capture_output=True, text=True, timeout=10)
        return resolution(*json.loads(read.stdout))
    except (OSError, ValueError, TypeError, subprocess.SubprocessError):
        return None
