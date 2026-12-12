#!/usr/bin/env python3
"""Send a Web Push (RFC 8291 aes128gcm) message to a UnifiedPush endpoint, like the ShareZone server will.

usage: webpush_send.py ENDPOINT_JSON MESSAGE [--plain]
ENDPOINT_JSON: {"url": ..., "p256dh": ..., "auth": ...} as written by the spike app.
The message gets " sent=<epoch ms>" appended so the app can compute delivery latency.
"""
import base64, json, os, sys, time, urllib.request

from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from cryptography.hazmat.primitives.kdf.hkdf import HKDF


def b64u(s: str) -> bytes:
    return base64.urlsafe_b64decode(s + "=" * (-len(s) % 4))


def hkdf(salt: bytes, ikm: bytes, info: bytes, n: int) -> bytes:
    return HKDF(algorithm=hashes.SHA256(), length=n, salt=salt, info=info).derive(ikm)


def encrypt(plaintext: bytes, ua_pub_b64: str, auth_b64: str) -> bytes:
    ua_pub = b64u(ua_pub_b64)
    auth = b64u(auth_b64)
    as_priv = ec.generate_private_key(ec.SECP256R1())
    as_pub = as_priv.public_key().public_bytes(serialization.Encoding.X962, serialization.PublicFormat.UncompressedPoint)
    ua_key = ec.EllipticCurvePublicKey.from_encoded_point(ec.SECP256R1(), ua_pub)
    secret = as_priv.exchange(ec.ECDH(), ua_key)
    ikm = hkdf(auth, secret, b"WebPush: info\x00" + ua_pub + as_pub, 32)
    salt = os.urandom(16)
    cek = hkdf(salt, ikm, b"Content-Encoding: aes128gcm\x00", 16)
    nonce = hkdf(salt, ikm, b"Content-Encoding: nonce\x00", 12)
    ct = AESGCM(cek).encrypt(nonce, plaintext + b"\x02", None)
    rs = 4096
    return salt + rs.to_bytes(4, "big") + bytes([len(as_pub)]) + as_pub + ct


def main():
    ep = json.load(open(sys.argv[1]))
    msg = f"{sys.argv[2]} sent={int(time.time() * 1000)}".encode()
    plain = "--plain" in sys.argv
    body = msg if plain else encrypt(msg, ep["p256dh"], ep["auth"])
    headers = {"TTL": "60", "Urgency": "high", "User-Agent": "sharezone-spike/0.1"}
    if not plain:
        headers["Content-Encoding"] = "aes128gcm"
    req = urllib.request.Request(ep["url"], data=body, headers=headers, method="POST")
    with urllib.request.urlopen(req, timeout=15) as r:
        print(r.status, r.read()[:200].decode(errors="replace"))


if __name__ == "__main__":
    main()
