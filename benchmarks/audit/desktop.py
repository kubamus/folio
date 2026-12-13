"""Run a child on a new Windows desktop without ever switching to that desktop."""
import ctypes as c
from ctypes import wintypes as w
import os
from pathlib import Path
import subprocess
import time
import uuid

kernel = c.WinDLL("kernel32", use_last_error=True)
user = c.WinDLL("user32", use_last_error=True)
CREATE_NO_WINDOW = 0x08000000
CREATE_UNICODE_ENVIRONMENT = 0x400
STARTF_USESTDHANDLES = 0x100
WAIT_TIMEOUT = 258


class Startup(c.Structure):
    _fields_ = [
        ("cb", w.DWORD), ("reserved", w.LPWSTR), ("desktop", w.LPWSTR), ("title", w.LPWSTR),
        ("x", w.DWORD), ("y", w.DWORD), ("width", w.DWORD), ("height", w.DWORD),
        ("cols", w.DWORD), ("rows", w.DWORD), ("fill", w.DWORD), ("flags", w.DWORD),
        ("show", w.WORD), ("reservedSize", w.WORD), ("reservedData", w.LPVOID),
        ("stdin", w.HANDLE), ("stdout", w.HANDLE), ("stderr", w.HANDLE),
    ]


class ProcessInfo(c.Structure):
    _fields_ = [("process", w.HANDLE), ("thread", w.HANDLE), ("pid", w.DWORD), ("tid", w.DWORD)]


def api(library, name, result, *arguments):
    fn = getattr(library, name)
    fn.argtypes = arguments
    fn.restype = result
    return fn


create_desktop = api(user, "CreateDesktopW", w.HANDLE, w.LPCWSTR, w.LPCWSTR, w.LPVOID,
                     w.DWORD, w.DWORD, w.LPVOID)
close_desktop = api(user, "CloseDesktop", w.BOOL, w.HANDLE)
create_process = api(kernel, "CreateProcessW", w.BOOL, w.LPCWSTR, w.LPWSTR, w.LPVOID,
                     w.LPVOID, w.BOOL, w.DWORD, w.LPVOID, w.LPCWSTR,
                     c.POINTER(Startup), c.POINTER(ProcessInfo))
close_handle = api(kernel, "CloseHandle", w.BOOL, w.HANDLE)
wait = api(kernel, "WaitForSingleObject", w.DWORD, w.HANDLE, w.DWORD)
exit_code = api(kernel, "GetExitCodeProcess", w.BOOL, w.HANDLE, c.POINTER(w.DWORD))
terminate = api(kernel, "TerminateProcess", w.BOOL, w.HANDLE, w.UINT)


class Desktop:
    def __init__(self):
        self.name = "FolioAudit" + uuid.uuid4().hex
        self.handle = create_desktop(self.name, None, None, 0, 0x10000000, None)
        if not self.handle:
            raise c.WinError(c.get_last_error())

    def __enter__(self):
        return self

    def __exit__(self, *args):
        close_desktop(self.handle)

    def launch(self, argv, log, extra_env=None):
        import msvcrt

        env = dict(os.environ)
        env.pop("FOLIO_DESKTOP_BENCH_ENTRIES", None)
        env.update(extra_env or {})
        block = c.create_unicode_buffer("".join(
            f"{k}={v}\0" for k, v in sorted(env.items(), key=lambda p: p[0].upper())
        ) + "\0")
        argv = [str(arg) for arg in argv]
        command = c.create_unicode_buffer(subprocess.list2cmdline(argv))
        info = ProcessInfo()
        start = Startup()
        start.cb = c.sizeof(Startup)
        start.desktop = "WinSta0\\" + self.name
        start.flags = STARTF_USESTDHANDLES
        with open(os.devnull, "rb") as null, Path(log).open("xb") as output:
            start.stdin = msvcrt.get_osfhandle(null.fileno())
            start.stdout = start.stderr = msvcrt.get_osfhandle(output.fileno())
            for handle in (start.stdin, start.stdout):
                os.set_handle_inheritable(handle, True)
            launched = time.perf_counter_ns()
            if not create_process(argv[0], command, None, None, True,
                                  CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT, block, None,
                                  c.byref(start), c.byref(info)):
                raise c.WinError(c.get_last_error())
        close_handle(info.thread)
        return Process(info.process, info.pid, launched)


class Process:
    def __init__(self, handle, pid, launched):
        self.handle = handle
        self.pid = pid
        self.launched = launched

    def running(self, timeout_ms=0):
        status = wait(self.handle, timeout_ms)
        if status not in (0, WAIT_TIMEOUT):
            raise c.WinError(c.get_last_error())
        return status == WAIT_TIMEOUT

    def finish(self, timeout_seconds):
        if self.running(int(timeout_seconds * 1000)):
            self.stop()
            raise TimeoutError(f"Audit process {self.pid} timed out")
        code = w.DWORD()
        if not exit_code(self.handle, c.byref(code)):
            raise c.WinError(c.get_last_error())
        close_handle(self.handle)
        self.handle = None
        if code.value != 0:
            raise RuntimeError(f"Audit process {self.pid} exited {code.value:#x}")

    def stop(self):
        if self.handle:
            if self.running():
                # This handle is held from CreateProcess. No PID or title-based lookup.
                terminate(self.handle, 1)
                wait(self.handle, 5000)
            close_handle(self.handle)
            self.handle = None
