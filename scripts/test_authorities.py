"""btest and fixtured hold private keys that anyone can read in our sources. That is harmless as long as
no machine trusts what they sign, so check-layout.py refuses a list of trusted certificates that has the
public key of one of them, or of an authority that our tests made."""
import base64
from pathlib import Path
import re

FIXTURES = Path(__file__).resolve().parents[1] / 'userland/crates/bu-tls/tests/data'
# The key of fixture.rs is the number one, and its public key the generator of P-256 (FIPS 186-5).
P256_GENERATOR = bytes.fromhex('046b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296'
                               '4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5')


def fields(der):
    """Each value of a DER file or of what a SEQUENCE has in it, with its head and without."""
    while der:
        length, head = der[1], 2
        if length & 0x80:
            head += length & 0x7f
            length = int.from_bytes(der[2:head], 'big')
        if head + length > len(der):
            raise ValueError('not a certificate')
        yield der[:head + length], der[head:head + length]
        der = der[head + length:]


def certificates(text):
    """The certificates of a PEM file."""
    for found in re.finditer(rb'-----BEGIN CERTIFICATE-----(.*?)-----END CERTIFICATE-----', text, re.S):
        yield base64.b64decode(found[1])


def public_key(certificate):
    """Its subjectPublicKeyInfo (RFC 5280, section 4.1), the sixth field after the version."""
    _, signed_and_signature = next(fields(certificate))
    _, signed = next(fields(signed_and_signature))
    parts = [whole for whole, _ in fields(signed)]
    return parts[6 if parts[0][0] == 0xa0 else 5]


def refuse(name, trusted):
    """Raise if one of the certificates `trusted` has a key of our tests."""
    made = {public_key(c) for file in sorted(FIXTURES.glob('*.pem')) for c in certificates(file.read_bytes())}
    if not made:
        raise ValueError(f'{FIXTURES} has no certificates to compare with')
    for certificate in trusted:
        key = public_key(certificate)
        if key in made or key.endswith(P256_GENERATOR):
            raise ValueError(f'{name}: trusts a certificate of our tests, whose private key is published')
