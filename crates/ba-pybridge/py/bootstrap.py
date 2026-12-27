import importlib.abc
import importlib.util
import os
import select
import struct
import sys
import sysconfig
import threading

# Include static package directories without executing their .pth files or sitecustomize.
_prefix = os.path.dirname(os.path.dirname(sys.executable))
_versioned = f'python{sys.version_info.major}.{sys.version_info.minor}'
for _path in dict.fromkeys((
    os.path.join(_prefix, 'lib', _versioned, 'site-packages'),
    sysconfig.get_path('purelib'), sysconfig.get_path('platlib'),
)):
    if _path not in sys.path and os.path.isdir(_path):
        sys.path.append(_path)

_parent = int(sys.argv[1])
_bulk_fd, _bulk_size = map(int, sys.argv[2:4])
_bulk_min = 64 * 1024
if os.getppid() != _parent:
    os._exit(1)
_pidfd = os.pidfd_open(_parent)
if os.getppid() != _parent:
    os._exit(1)


def _parent_exit():
    poll = select.poll()
    poll.register(_pidfd, select.POLLIN)
    poll.poll()
    os._exit(1)


threading.Thread(target=_parent_exit, daemon=True).start()
_input = os.fdopen(os.dup(0), 'rb')
_output = os.fdopen(os.dup(1), 'wb')
# User output is not part of the pipe protocol, including writes from C extensions.
_null = os.open('/dev/null', os.O_RDONLY)
os.dup2(_null, 0)
os.close(_null)
os.dup2(2, 1)
_MISSING = object()


def _decode(data):
    at = 0

    def raw(n):
        nonlocal at
        if n > len(data) - at:
            raise ValueError('truncated Python bridge value')
        result = data[at:at+n]
        at += n
        return result

    def number(fmt):
        nonlocal at
        value, = struct.unpack_from(fmt, data, at)
        at += struct.calcsize(fmt)
        return value

    def string():
        return bytes(raw(number('<I'))).decode('utf-8')

    def value():
        tag = number('<B')
        if tag < 3:
            return (None, False, True)[tag]
        if tag == 3:
            return number('<q')
        if tag == 4:
            return number('<d')
        if tag == 5:
            return string()
        if tag == 6:
            return bytes(raw(number('<I')))
        if tag == 7:
            return [value() for _ in range(number('<I'))]
        if tag == 8:
            return {string(): value() for _ in range(number('<I'))}
        if tag == 9:
            return _MISSING
        if tag == 10:
            offset, size = number('<I'), number('<I')
            if size < _bulk_min or offset + size > _bulk_size:
                raise ValueError('invalid BAP1 bulk range')
            result = os.pread(_bulk_fd, size, offset)
            if len(result) != size:
                raise ValueError('truncated BAP1 bulk range')
            return result
        raise ValueError('unknown Python bridge value tag')

    result = value()
    if at != len(data):
        raise ValueError('extra data after Python bridge value')
    return result


def _receive():
    head = _input.read(4)
    if not head:
        raise EOFError
    size, = struct.unpack('<I', head)
    payload = _input.read(size)
    if len(payload) != size or not payload.startswith(b'BAP1'):
        raise ValueError('invalid Python bridge frame (BAP1)')
    return _decode(memoryview(payload)[4:])


def _send(message):
    out = bytearray(b'\0\0\0\0BAP1')
    used = 0

    def blob(data):
        out.extend(struct.pack('<I', len(data)))
        out.extend(data)

    def value(item):
        nonlocal used
        if item is None:
            out.append(0)
        elif isinstance(item, bool):
            out.append(1 + item)
        elif isinstance(item, int):
            out.extend(struct.pack('<Bq', 3, item))
        elif isinstance(item, float):
            out.extend(struct.pack('<Bd', 4, item))
        elif isinstance(item, str):
            out.append(5)
            blob(item.encode('utf-8'))
        elif isinstance(item, (bytes, bytearray, memoryview)):
            item = memoryview(item).cast('B')
            if _bulk_min <= len(item) <= _bulk_size - used:
                out.extend(struct.pack('<BII', 10, used, len(item)))
                offset = _bulk_size + used
                used += len(item)
                while item:
                    n = os.pwrite(_bulk_fd, item, offset)
                    if not n: raise OSError('truncated BAP1 bulk write')
                    item, offset = item[n:], offset+n
            else:
                out.append(6)
                blob(item)
        elif isinstance(item, (tuple, list)):
            out.extend(struct.pack('<BI', 7, len(item)))
            for nested in item:
                value(nested)
        elif isinstance(item, dict):
            out.extend(struct.pack('<BI', 8, len(item)))
            for key, nested in item.items():
                blob(key.encode('utf-8'))
                value(nested)
        elif item is _MISSING:
            out.append(9)
        else:
            raise TypeError(f'cannot encode {type(item).__name__} for the Baku session')

    value(message)
    struct.pack_into('<I', out, 0, len(out)-4)
    _output.write(out)
    _output.flush()


class _BridgeError(RuntimeError):
    pass


def _call(name, *args):
    if threading.current_thread() is not threading.main_thread():
        raise RuntimeError('Blender RNA is available only on the Python bridge thread')
    _send(['callback', [name, *args]])
    tag, response = _receive()
    if tag == 'ok':
        return response
    raise _BridgeError(response)


class _Sources(importlib.abc.MetaPathFinder, importlib.abc.Loader):
    def __init__(self, sources):
        self.sources = sources

    def find_spec(self, fullname, path=None, target=None):
        if fullname in self.sources:
            return importlib.util.spec_from_loader(fullname, self, is_package=fullname in {'bpy', 'mathutils', 'bmesh'})

    def create_module(self, spec):
        return None

    def exec_module(self, module):
        name = module.__name__
        module.__dict__.update(_rpc=_call, _missing=_MISSING)
        exec(compile(self.sources[name], f'<baku:{name}>', 'exec'), module.__dict__)


sys.meta_path.insert(0, _Sources(_receive()))
try:
    import _ba_worker
    _ba_worker.serve(_receive, _send)
except EOFError:
    pass
