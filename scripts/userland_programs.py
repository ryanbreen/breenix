"""Select installable userland packages for ordinary and dev images."""
import tomllib


def program_name(manifest_path):
    # Cargo also discovers btest-only library adapters under src/bin/.
    # A library crate with a program to install, such as bu, declares it in [[bin]].
    manifest = tomllib.loads(manifest_path.read_text())
    if (manifest_path.parent / 'src/main.rs').is_file() or manifest.get('bin'):
        return manifest['package']['name']
    return None
