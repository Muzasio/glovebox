"""Mode B: joins a unix socket to a port inside the VM (Firecracker vsock "CONNECT <port>" handshake)."""
import os, socket, sys, threading, time

VSOCK, LISTEN, PORT = sys.argv[1], sys.argv[2], int(sys.argv[3])

def vm_conn():
    v = socket.socket(socket.AF_UNIX)
    v.connect(VSOCK)
    v.sendall(f"CONNECT {PORT}\n".encode())
    line = b""
    while not line.endswith(b"\n") and len(line) < 64:
        b = v.recv(1)
        if not b:
            break
        line += b
    if not line.startswith(b"OK "):
        v.close()
        raise OSError("vm port not ready")
    return v

def pipe(a, b):
    try:
        while data := a.recv(65536):
            b.sendall(data)
    except OSError:
        pass
    for s in (a, b):
        try:
            s.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass

# Open the socket only when the VM's display server answers.
for _ in range(240):
    try:
        vm_conn().close()
        break
    except OSError:
        time.sleep(0.25)
else:
    sys.exit("bridge: display in the VM did not start")

srv = socket.socket(socket.AF_UNIX)
srv.bind(LISTEN)
os.chmod(LISTEN, 0o666)
srv.listen(4)
while True:
    c, _ = srv.accept()
    try:
        v = vm_conn()
    except OSError:
        c.close()
        continue
    threading.Thread(target=pipe, args=(c, v), daemon=True).start()
    threading.Thread(target=pipe, args=(v, c), daemon=True).start()
