"""Run the real checker and inspect its reservation before each child starts."""

import runpy
import socket
import sys
import weakref

reservation = None
probes = 0


def inspect(event, args):
    global reservation, probes
    if event == "socket.bind" and args[1] == ("127.0.0.1", 0):
        # Keeping a strong reference here could hide a premature release.
        reservation = weakref.ref(args[0])
    elif event == "subprocess.Popen":
        sock = reservation() if reservation else None
        if sock is None or sock.fileno() < 0:
            raise RuntimeError("no live loopback reservation")
        host, port = sock.getsockname()
        if args[3]["WH_URL"] != f"http://{host}:{port}":
            raise RuntimeError("probe address differs from the reserved address")
        # A connect attempt can time out on macOS. Ask the kernel directly.
        if sock.getsockopt(socket.SOL_SOCKET, socket.SO_ACCEPTCONN):
            raise RuntimeError("reserved service socket is listening")
        probes += 1


sys.addaudithook(inspect)
checker = runpy.run_path(sys.argv[1])
status = checker["main"](sys.argv[2:])
if not probes:
    raise RuntimeError("no service socket inspected")
sys.exit(status)
