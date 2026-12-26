"""The kernel and panic console surfaces must follow the admitted kernel mode."""
import pathlib
import re
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]


class ConsoleGeometryTest(unittest.TestCase):
    def test_geometry_comes_from_the_kernel_mode(self):
        screen = (ROOT / "kernel/src/gpu/screen.rs").read_text()
        console = (ROOT / "kernel/src/gpu/console.rs").read_text()
        for source in (screen, console):
            self.assertNotRegex(source, r"\bconst\s+(?:WIDTH|HEIGHT|PITCH)\s*:")
            self.assertRegex(source, r"c\.display\.modes\[display::KERNEL_MODE\]")
        self.assertRegex(console, r"width:\s*self\.width")
        self.assertRegex(console, r"height:\s*self\.height")
        self.assertRegex(console, r"scratch:\s*\[\[self\.width,\s*self\.height\]")

    def test_the_screens_rows_are_the_recorded_pitch_apart(self):
        # A readback goes by the pitch the core records, which is more than 4 bytes a pixel at 4112 pixels.
        screen = (ROOT / "kernel/src/gpu/screen.rs").read_text()
        layout = (ROOT / "kernel/src/console/display/gpu_core.rs").read_text()
        self.assertRegex(screen, r"fn pitch\(width: usize\) -> usize \{\s*console::pitch_of\(kind::TARGET, format::B8G8R8A8,")
        self.assertRegex(screen, r"let bytes = pitch\(mode\.width as usize\) \* mode\.height as usize;")
        for source in (screen, layout):
            self.assertNotRegex(source, r"(?:width|height)(?: as usize)? \* 4\b")
        self.assertEqual(layout.count("screen::pitch(width)"), 2)


if __name__ == "__main__":
    unittest.main()
