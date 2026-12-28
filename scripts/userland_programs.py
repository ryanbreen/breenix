"""Select installable userland packages for ordinary and dev images."""
import tomllib


def program_name(manifest_path):
    # Cargo also discovers btest-only library adapters under src/bin/. A program to install has src/main.rs.
    manifest = tomllib.loads(manifest_path.read_text())
    # The image links this command's library into the existing PID 1.
    # Its standalone executable only exercises the client under btest.
    if manifest['package']['name'] == 'init':
        return None
    if (manifest_path.parent / 'src/main.rs').is_file():
        return manifest['package']['name']
    return None
