"""Request UAC before Inno's outer loader creates its protected temporary directory.

Inno pads this manifest field. Replacing only that fixed-size resource keeps the
embedded setup offsets unchanged. Apply this step before Authenticode signing.
"""
import ctypes
from ctypes import wintypes
from pathlib import Path
import re
import sys


def require_admin(path):
    kernel = ctypes.WinDLL('kernel32', use_last_error=True)
    kernel.LoadLibraryExW.argtypes = [wintypes.LPCWSTR, wintypes.HANDLE, wintypes.DWORD]
    kernel.LoadLibraryExW.restype = wintypes.HMODULE
    kernel.FindResourceW.argtypes = [wintypes.HMODULE, ctypes.c_void_p, ctypes.c_void_p]
    kernel.FindResourceW.restype = wintypes.HANDLE
    kernel.LoadResource.argtypes = [wintypes.HMODULE, wintypes.HANDLE]
    kernel.LoadResource.restype = wintypes.HANDLE
    kernel.LockResource.argtypes = [wintypes.HANDLE]
    kernel.LockResource.restype = ctypes.c_void_p
    kernel.SizeofResource.argtypes = [wintypes.HMODULE, wintypes.HANDLE]
    kernel.SizeofResource.restype = wintypes.DWORD
    kernel.FreeLibrary.argtypes = [wintypes.HMODULE]
    module = kernel.LoadLibraryExW(str(path.resolve()), None, 2)
    if not module:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        resource = kernel.FindResourceW(module, 1, 24)
        if not resource:
            raise ctypes.WinError(ctypes.get_last_error())
        loaded = kernel.LoadResource(module, resource)
        pointer = kernel.LockResource(loaded)
        if not pointer:
            raise ctypes.WinError(ctypes.get_last_error())
        manifest = ctypes.string_at(pointer, kernel.SizeofResource(module, resource))
    finally:
        kernel.FreeLibrary(module)
    if b'level="requireAdministrator"' in manifest:
        return
    pattern = rb'level="asInvoker"( +)uiAccess'
    match = re.search(pattern, manifest)
    if not match or len(match[1]) < 12:
        raise RuntimeError('Unexpected Inno bootstrap manifest; administrative startup was not configured')
    replacement = b'level="requireAdministrator"' + b' ' * (len(match[1]) - 11) + b'uiAccess'
    updated = manifest[:match.start()] + replacement + manifest[match.end():]
    if len(updated) != len(manifest):
        raise RuntimeError('Installer manifest must retain its original resource size')
    data = path.read_bytes()
    if data.count(manifest) != 1:
        raise RuntimeError('Cannot uniquely locate the bootstrap manifest resource')
    path.write_bytes(data.replace(manifest, updated, 1))
    print('Inno bootstrap: requireAdministrator (UAC before temporary extraction)')


if __name__ == '__main__':
    require_admin(Path(sys.argv[1]))
