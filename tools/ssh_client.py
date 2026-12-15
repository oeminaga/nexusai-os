import socket, sys, struct, os
from cryptography.hazmat.primitives.ciphers.aead import ChaCha20Poly1305
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.kdf.hkdf import HKDF

def main(host='127.0.0.1', port=2222):
    s = socket.socket()
    s.connect((host, port))

    # KEX phase
    print("<-", s.recv(1024).decode(errors='replace').strip())
    s.send(b"SSH-2.0-PythonMock\r\n")
    print("<-", s.recv(1024).decode(errors='replace').strip())
    s.send(b"KEXINIT_ACK\n")
    print("<-", s.recv(1024).decode(errors='replace').strip())
    s.send(b"KEXDH_ACK\n")
    print("<-", s.recv(1024).decode(errors='replace').strip())
    s.send(b"NEWKEYS_ACK\n")

    # Derive keys exactly like NexusAI OS ssh_crypto.rs
    shared_secret = bytes([(i * 7 + 42) & 0xff for i in range(32)])
    exchange_hash = bytes([((31 - i) * 13 + 19) & 0xff for i in range(32)])

    prk = HKDF(algorithm=hashes.SHA256(), length=32, salt=exchange_hash, info=None).derive(shared_secret)
    hkdf_expand = lambda info, length: HKDF(algorithm=hashes.SHA256(), length=length, salt=None, info=info).derive(prk)

    c2s_key = hkdf_expand(b"client to server encryption key", 32)
    s2c_key = hkdf_expand(b"server to client encryption key", 32)
    c2s_iv = hkdf_expand(b"client to server iv", 12)
    s2c_iv = hkdf_expand(b"server to client iv", 12)

    c2s_cipher = ChaCha20Poly1305(c2s_key)
    s2c_cipher = ChaCha20Poly1305(s2c_key)

    c2s_seq = 0
    s2c_seq = 0

    def decrypt(data):
        nonlocal s2c_seq
        aad = data[:4]
        ciphertext = data
        try:
            pt = s2c_cipher.decrypt(s2c_iv, ciphertext, aad)
            s2c_seq += 1
            payload_len = pt[4]
            return pt[6:6+payload_len]
        except Exception as e:
            return b"DECRYPT_ERROR"

    def encrypt(pt_type, payload):
        nonlocal c2s_seq
        pad_len = 4
        pkt_len = 1 + len(payload) + pad_len
        pt = struct.pack(">I", pkt_len) + bytes([pad_len, pt_type]) + payload + b'\x00'*pad_len
        aad = pt[:4]
        ct = c2s_cipher.encrypt(c2s_iv, pt, aad)
        c2s_seq += 1
        return ct

    print("--- ENCRYPTION ESTABLISHED ---")

    while True:
        try:
            data = s.recv(1024)
            if not data: break
            # Simple assumption: 1 packet per recv
            dec = decrypt(data)
            dec_str = dec.decode(errors='replace')
            sys.stdout.write(dec_str)
            sys.stdout.flush()
            if b"password:" in dec:
                s.send(encrypt(1, b"nexusai"))
            elif b"nexusai>" in dec or b"sftp>" in dec or b"attached" in dec or b"Welcome" in dec:
                cmd = sys.stdin.readline().strip()
                s.send(encrypt(1, cmd.encode()))
        except KeyboardInterrupt:
            break

if __name__ == '__main__':
    main(sys.argv[1] if len(sys.argv)>1 else '127.0.0.1', int(sys.argv[2]) if len(sys.argv)>2 else 2222)
