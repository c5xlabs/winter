"""Run the real checker with a guard against turning its reservation into a listener."""

import runpy
import socket
import sys
from unittest.mock import patch

class Reservation(socket.socket):
    def listen(self, *args, **kwargs):
        raise RuntimeError("checker attempted to listen on the reserved service socket")


# Use real sockets, without retaining a reference that could mask an early close.
# A TCP connection to a bound non-listener can time out on macOS.
with patch.object(socket, "socket", Reservation):
    checker = runpy.run_path(sys.argv[1])
    sys.exit(checker["main"](sys.argv[2:]))
