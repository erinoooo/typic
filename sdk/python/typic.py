"""A small Python client for the Typic protocol (version 1).

Typic listens on a Unix domain socket. This client performs the `hello` handshake, sends
requests, and reads responses and session events. It is intentionally dependency-free.

    from typic import Client

    with Client("/run/user/1000/typic/typic.sock") as client:
        session = client.create_session(workspace="/home/me/project")
        client.subscribe(session["id"])
        client.send_message(session["id"], "hello")
        for event in client.events():
            print(event)
            if event["event"]["type"] == "turn_finished":
                break
"""

from __future__ import annotations

import json
import os
import socket
from collections import deque
from typing import Any, Iterator

DEFAULT_SOCKET = os.environ.get(
    "TYPIC_SOCKET",
    os.path.join(
        os.environ.get("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}"),
        "typic",
        "typic.sock",
    ),
)


class TypicError(RuntimeError):
    """A protocol error response, or a broken connection."""

    def __init__(self, code: str, message: str):
        super().__init__(f"{code}: {message}")
        self.code = code
        self.message = message


class Client:
    def __init__(self, path: str = DEFAULT_SOCKET, name: str = "typic-python/0.1"):
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.connect(path)
        self._attach(sock, name)

    @classmethod
    def connect_tcp(
        cls, host: str, port: int, token: str, name: str = "typic-python/0.1"
    ) -> "Client":
        sock = socket.create_connection((host, port))
        sock.sendall(token.encode() + b"\n")
        client = cls.__new__(cls)
        client._attach(sock, name)
        return client

    def _attach(self, sock: socket.socket, name: str) -> None:
        self._socket = sock
        self._file = sock.makefile("rwb")
        self._next_id = 1
        self._backlog: deque[dict[str, Any]] = deque()
        hello = self.call("hello", protocol_version=1, client=name)
        if hello.get("protocol_version") != 1:
            raise TypicError(
                "version_mismatch", f"service speaks {hello.get('protocol_version')}"
            )

    def __enter__(self) -> "Client":
        return self

    def __exit__(self, *_: object) -> None:
        self.close()

    def close(self) -> None:
        try:
            self._file.close()
        finally:
            self._socket.close()

    def _send(self, frame: dict[str, Any]) -> int:
        request_id = self._next_id
        self._next_id += 1
        frame["id"] = request_id
        self._file.write(json.dumps(frame, separators=(",", ":")).encode() + b"\n")
        self._file.flush()
        return request_id

    def call(self, method: str, **params: Any) -> Any:
        """Sends one request and waits for its response.

        Any events that arrive first are kept and returned by `next_frame` later.
        """
        request_id = self._send({"method": method, **params})
        seen: list[dict[str, Any]] = []
        while True:
            frame = self._read()
            if frame is None:
                raise TypicError("closed", "the service closed the connection")
            if frame.get("type") == "response" and frame.get("id") == request_id:
                self._backlog.extendleft(reversed(seen))
                if "error" in frame:
                    error = frame["error"]
                    raise TypicError(error.get("code", "error"), error.get("message", ""))
                return frame.get("result", {})
            seen.append(frame)

    def _read(self) -> dict[str, Any] | None:
        line = self._file.readline()
        if not line:
            return None
        return json.loads(line)

    def next_frame(self) -> dict[str, Any] | None:
        if self._backlog:
            return self._backlog.popleft()
        return self._read()

    def events(self) -> Iterator[dict[str, Any]]:
        """Yields `event` frames forever (or until the connection closes)."""
        while True:
            frame = self.next_frame()
            if frame is None:
                return
            if frame.get("type") == "event":
                yield frame

    # Convenience methods -------------------------------------------------
    def create_session(self, **params: Any) -> dict[str, Any]:
        return self.call("create_session", **params)["session"]

    def list_sessions(self) -> list[dict[str, Any]]:
        return self.call("list_sessions")["sessions"]

    def subscribe(self, session_id: str) -> dict[str, Any]:
        return self.call("subscribe", session_id=session_id)["session"]

    def send_message(
        self, session_id: str, text: str, attachments: list[str] | None = None
    ) -> None:
        self.call(
            "send_message",
            session_id=session_id,
            text=text,
            attachments=[{"path": path} for path in (attachments or [])],
        )

    def cancel(self, session_id: str) -> bool:
        return bool(self.call("cancel", session_id=session_id).get("cancelled"))

    def permission_reply(
        self, session_id: str, request_id: int, allow: bool, remember: bool = False
    ) -> None:
        self.call(
            "permission_reply",
            session_id=session_id,
            request_id=request_id,
            allow=allow,
            remember=remember,
        )
