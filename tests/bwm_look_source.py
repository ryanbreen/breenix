"""bwm's own look, for the host harnesses that compile parts of it."""
from pathlib import Path

PATH = Path(__file__).resolve().parents[1] / 'userspace/programs/src/bwm/look.rs'

# The module and bwm's accessor for it, so a harness draws and measures with the look's
# tokens and holds no chrome size or colour of its own.
LOOK = f'''
#[allow(dead_code)]
#[path = "{PATH}"]
mod look;
fn look() -> &'static look::Look {{ look::active() }}
'''
