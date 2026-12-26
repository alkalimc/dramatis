"""Non-blocking readers compatible with Rust's File::try_lock_shared."""

from __future__ import annotations

import os
from collections.abc import Iterator
from contextlib import ExitStack, contextmanager
from pathlib import Path
from typing import BinaryIO

if os.name == "nt":
    import ctypes
    import msvcrt
    from ctypes import wintypes

    class _Overlapped(ctypes.Structure):
        _fields_ = [
            ("Internal", ctypes.c_size_t), ("InternalHigh", ctypes.c_size_t),
            ("Offset", wintypes.DWORD), ("OffsetHigh", wintypes.DWORD),
            ("hEvent", wintypes.HANDLE),
        ]

    _kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    _range = [wintypes.DWORD, wintypes.DWORD, wintypes.DWORD, ctypes.POINTER(_Overlapped)]
    _kernel.LockFileEx.argtypes = [wintypes.HANDLE, wintypes.DWORD, *_range]
    _kernel.UnlockFileEx.argtypes = [wintypes.HANDLE, *_range]
    _MAX = 0xFFFFFFFF
    _FAIL_IMMEDIATELY = 1

    @contextmanager
    def _shared(file: BinaryIO) -> Iterator[None]:
        handle = wintypes.HANDLE(msvcrt.get_osfhandle(file.fileno()))
        offset = ctypes.byref(_Overlapped())
        # CRT locking is exclusive even in read mode. Match Rust's shared byte range.
        if not _kernel.LockFileEx(handle, _FAIL_IMMEDIATELY, 0, _MAX, _MAX, offset):
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            yield
        finally:
            if not _kernel.UnlockFileEx(handle, 0, _MAX, _MAX, offset):
                raise ctypes.WinError(ctypes.get_last_error())
else:
    import fcntl

    @contextmanager
    def _shared(file: BinaryIO) -> Iterator[None]:
        fcntl.flock(file, fcntl.LOCK_SH | fcntl.LOCK_NB)
        try:
            yield
        finally:
            fcntl.flock(file, fcntl.LOCK_UN)


@contextmanager
def _reserve(path: Path) -> Iterator[None]:
    """Keep a stable reservation across profile selection and both credential lookups.

    Every Rust engine creates a permanent sidecar before editing the file or key.
    For a standalone or read-only TOML without a sidecar, lock the file itself and
    discard the result if an engine starts or the file is replaced in the meantime.
    Forge never creates, removes or writes either file.
    """
    sidecar = path.with_name(path.name + ".lock")
    try:
        file = sidecar.open("rb")
        locked = sidecar
    except FileNotFoundError:
        file = path.open("rb")
        locked = path

    def check() -> None:
        if not os.path.samestat(os.fstat(file.fileno()), locked.stat()):
            raise OSError("endpoint reservation replaced")
        if locked == path:
            try:
                sidecar.stat()
            except FileNotFoundError:
                return
            raise OSError("endpoint reservation created")

    with file, _shared(file):
        check()
        yield
        check()


@contextmanager
def read_guard(path: Path) -> Iterator[None]:
    """A user-supplied symlink and its target can each have an engine sidecar."""
    with ExitStack() as stack:
        stack.enter_context(_reserve(path))
        if path.is_symlink():
            stack.enter_context(_reserve(path.resolve(strict=True)))
        yield
