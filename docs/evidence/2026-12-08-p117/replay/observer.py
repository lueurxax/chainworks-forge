"""Bound the worker's named path operations after interpreter/module startup."""

import ctypes
import errno
import os
import sys
import time

from transport import compact


SINGLE_PATH = {'open','os.listdir','os.scandir','os.mkdir','os.remove','os.rmdir','os.chdir','os.truncate',
               'os.chmod','os.chown','os.utime','os.getxattr','os.setxattr','os.removexattr','os.listxattr'}
DOUBLE_PATH = {'os.rename','os.link','os.symlink'}


def event(kind, **fields):
    row = {'event': kind, 'clock_ns': time.perf_counter_ns(), 'pid': os.getpid(), **fields}
    os.write(2, compact(row) + b'\n')


def pathname(value):
    if isinstance(value, (str, bytes, os.PathLike)):
        return os.fsdecode(value)
    return None


def install_observer():
    def audit(action, args):
        if action in SINGLE_PATH | DOUBLE_PATH:
            count = 2 if action in DOUBLE_PATH else 1
            paths = [pathname(v) for v in args[:count] if pathname(v) is not None]
            if paths:
                event('path_attempt', op=action, paths=paths)
    sys.addaudithook(audit)
    # CPython has no audit event for these path metadata calls.
    def instrument(name, original):
        def observed(path, *args, **kwargs):
            value = pathname(path)
            if value is not None:
                event('path_attempt', op='os.' + name, paths=[value])
            return original(path,*args,**kwargs)
        return observed
    for name in ('stat','lstat','access','readlink'):
        setattr(os,name,instrument(name,getattr(os,name)))


def restrict_named_io():
    lib = ctypes.CDLL('/usr/lib/libsandbox.dylib', use_errno=True)
    lib.sandbox_init.argtypes = [ctypes.c_char_p,ctypes.c_uint64,ctypes.POINTER(ctypes.c_char_p)]
    lib.sandbox_init.restype = ctypes.c_int
    error = ctypes.c_char_p()
    profile = b'(version 1) (allow default) (deny file-read* file-write*)'
    result = lib.sandbox_init(profile,0,ctypes.byref(error))
    if result:
        message = error.value.decode() if error.value else os.strerror(ctypes.get_errno())
        raise OSError('macOS sandbox_init: '+message)
    return profile.decode()


def attempt(name, function, should_allow):
    try:
        result = function()
    except OSError as err:
        event('probe_result', operation=name, success=False, errno=err.errno)
        if should_allow or err.errno not in (errno.EPERM, errno.EACCES):
            raise
        return None
    if not should_allow:
        raise AssertionError(f'Unexpected path access: {name}')
    event('probe_result', operation=name, success=True)
    return result


def probes(paths, should_allow):
    old, source, target = paths
    def read(path):
        with open(path,'rb') as handle:
            return handle.read()
    attempt('old_name_stat',lambda:os.stat(old),should_allow)
    attempt('old_name_open_read',lambda:read(old),should_allow)
    child = os.fork()
    if child == 0:
        def write():
            with open(source,'wb') as handle:
                handle.write(b'child handoff after restart')
        try:
            attempt('child_open_write',write,should_allow)
            # Supervisor pre-created this source for the denial branch as well.
            attempt('child_rename',lambda:os.rename(source,target),should_allow)
            os._exit(0)
        except BaseException:
            os._exit(65)
    _, status = os.waitpid(child,0)
    assert os.waitstatus_to_exitcode(status) == 0
    result = attempt('parent_read_renamed',lambda:read(target),should_allow)
    if should_allow:
        assert result == b'child handoff after restart'
    event('probes_complete',child_pid=child,permitted=should_allow)
