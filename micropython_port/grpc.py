# grpc -- lightweight NexusAI OS stub for MicroPython bare-metal
# Provides: Channel, stub helpers, Status/StatusCode, metadata,
#           interceptors, experimental stubs matching the grpc Python API.
# All network operations raise NotImplementedError on bare-metal.
# Useful for offline proto-message construction and API surface testing.
# Constraints: no @property, no set(), no collections, no networking

_bstr        = str
_blist       = list
_blen        = len
_bdict       = dict
_bisinstance = isinstance

try:
    import _os as _root_os
except ImportError:
    _root_os = None

_REQ_PATH  = '/tmp/gq'
_RESP_PATH = '/tmp/gs'

# ─── Status codes ────────────────────────────────────────────────────────────

class _Code:
    """Enum-like status code object with .value tuple and .name string."""
    def __init__(self, code, name):
        self.value = (code, name)
        self.name  = name
    def __repr__(self):
        return 'StatusCode.{}'.format(self.name)

class StatusCode:
    OK                  = _Code(0,  'OK')
    CANCELLED           = _Code(1,  'CANCELLED')
    UNKNOWN             = _Code(2,  'UNKNOWN')
    INVALID_ARGUMENT    = _Code(3,  'INVALID_ARGUMENT')
    DEADLINE_EXCEEDED   = _Code(4,  'DEADLINE_EXCEEDED')
    NOT_FOUND           = _Code(5,  'NOT_FOUND')
    ALREADY_EXISTS      = _Code(6,  'ALREADY_EXISTS')
    PERMISSION_DENIED   = _Code(7,  'PERMISSION_DENIED')
    RESOURCE_EXHAUSTED  = _Code(8,  'RESOURCE_EXHAUSTED')
    FAILED_PRECONDITION = _Code(9,  'FAILED_PRECONDITION')
    ABORTED             = _Code(10, 'ABORTED')
    OUT_OF_RANGE        = _Code(11, 'OUT_OF_RANGE')
    UNIMPLEMENTED       = _Code(12, 'UNIMPLEMENTED')
    INTERNAL            = _Code(13, 'INTERNAL')
    UNAVAILABLE         = _Code(14, 'UNAVAILABLE')
    DATA_LOSS           = _Code(15, 'DATA_LOSS')
    UNAUTHENTICATED     = _Code(16, 'UNAUTHENTICATED')


# ─── Exceptions ──────────────────────────────────────────────────────────────

class RpcError(Exception):
    def __init__(self, code=None, details=''):
        super().__init__(_bstr(details))
        self._code    = code if code is not None else StatusCode.UNAVAILABLE
        self._details = _bstr(details)
    def code(self):               return self._code
    def details(self):            return self._details
    def trailing_metadata(self):  return []
    def initial_metadata(self):   return []

class FutureTimeoutError(RpcError): pass
class FutureCancelledError(RpcError): pass
class FutureNotDoneError(Exception): pass


# ─── Metadata ────────────────────────────────────────────────────────────────

class AuthMetadataContext:
    def __init__(self, service_url='', method_name=''):
        self.service_url = service_url
        self.method_name = method_name


class AuthMetadataPlugin:
    def __call__(self, context, callback):
        callback([], None)


class AuthMetadataPluginCredentials:
    def __init__(self, plugin): self._plugin = plugin


# ─── Channel connectivity ────────────────────────────────────────────────────

class ChannelConnectivity:
    IDLE              = 'IDLE'
    CONNECTING        = 'CONNECTING'
    READY             = 'READY'
    TRANSIENT_FAILURE = 'TRANSIENT_FAILURE'
    SHUTDOWN          = 'SHUTDOWN'


# ─── Channel options ─────────────────────────────────────────────────────────

class ChannelOptions:
    SINGLE_THREADED_UNARY_STREAM = 'grpc.single_threaded_unary_stream'
    MAX_SEND_MESSAGE_LENGTH      = 'grpc.max_send_message_length'
    MAX_RECEIVE_MESSAGE_LENGTH   = 'grpc.max_receive_message_length'
    ENABLE_RETRIES               = 'grpc.enable_retries'
    MAX_CONNECTION_AGE_MS        = 'grpc.max_connection_age_ms'
    KEEPALIVE_TIME_MS            = 'grpc.keepalive_time_ms'
    KEEPALIVE_TIMEOUT_MS         = 'grpc.keepalive_timeout_ms'


# ─── Compression ─────────────────────────────────────────────────────────────

class Compression:
    NoCompression  = 'NoCompression'
    Deflate        = 'Deflate'
    Gzip           = 'Gzip'


# ─── Credentials ─────────────────────────────────────────────────────────────

class ChannelCredentials:
    def __init__(self, _creds_data=None):
        self._data = _creds_data or {}

class CallCredentials:
    def __init__(self, _plugin=None): self._plugin = _plugin

class ServerCredentials:
    def __init__(self, _data=None): self._data = _data

def ssl_channel_credentials(root_certificates=None, private_key=None,
                             certificate_chain=None):
    return ChannelCredentials({'type': 'ssl'})

def local_channel_credentials(local_connect_type=None):
    return ChannelCredentials({'type': 'local'})

def composite_channel_credentials(channel_credentials, *call_credentials):
    return ChannelCredentials({'type': 'composite'})

def composite_call_credentials(*call_credentials):
    return CallCredentials()

def metadata_call_credentials(metadata_plugin, name=None):
    return CallCredentials(metadata_plugin)

def access_token_call_credentials(access_token):
    return CallCredentials()

def ssl_server_credentials(private_key_certificate_chain_pairs,
                            root_certificates=None, require_client_auth=False):
    return ServerCredentials({'type': 'ssl'})

def insecure_channel_credentials():
    return ChannelCredentials({'type': 'insecure'})


# ─── Future ──────────────────────────────────────────────────────────────────

class Future:
    def __init__(self, result=None, exception=None):
        self._result    = result
        self._exception = exception
        self._callbacks = []
        self._cancelled = False
        self._done      = result is not None or exception is not None

    def result(self, timeout=None):
        if not self._done:
            raise FutureNotDoneError("Future result not yet available")
        if self._exception: raise self._exception
        return self._result

    def set_result(self, value):
        self._result = value
        self._done   = True
        for cb in self._callbacks:
            cb(self)

    def set_exception(self, exc):
        self._exception = exc
        self._done      = True
        for cb in self._callbacks:
            cb(self)

    def exception(self, timeout=None): return self._exception
    def cancelled(self):               return self._cancelled
    def done(self):                    return self._done
    def running(self):                 return not self._done
    def add_done_callback(self, fn):   self._callbacks.append(fn)
    def cancel(self):                  self._cancelled = True; return True
    def traceback(self, timeout=None): return None
    def initial_metadata(self):        return []
    def trailing_metadata(self):       return []
    def code(self):                    return StatusCode.OK
    def details(self):                 return ''


# ─── Call context ────────────────────────────────────────────────────────────

class CallContext:
    def __init__(self, invocation_metadata=None, timeout=None):
        self.invocation_metadata = invocation_metadata or []
        self.timeout             = timeout

    def initial_metadata(self):  return []
    def trailing_metadata(self): return []
    def code(self):              return StatusCode.OK
    def details(self):           return ''
    def is_active(self):         return False
    def cancel(self):            pass
    def time_remaining(self):    return self.timeout


# ─── Channel ─────────────────────────────────────────────────────────────────

class Channel:
    def __init__(self, target='', credentials=None, options=None,
                 compression=None):
        self._target      = _bstr(target)
        self._credentials = credentials
        self._options     = _blist(options or [])
        self._connectivity = ChannelConnectivity.SHUTDOWN  # no real connection

    def connectivity_state(self, try_to_connect=False):
        return ChannelConnectivity.SHUTDOWN

    def subscribe(self, callback, try_to_connect=False):
        pass

    def unsubscribe(self, callback):
        pass

    def close(self):
        pass

    def __enter__(self):  return self
    def __exit__(self, *_): self.close()

    def unary_unary(self, method, request_serializer=None,
                    response_deserializer=None):
        return _MethodStub(self, method, 'unary_unary',
                           request_serializer, response_deserializer)

    def unary_stream(self, method, request_serializer=None,
                     response_deserializer=None):
        return _MethodStub(self, method, 'unary_stream',
                           request_serializer, response_deserializer)

    def stream_unary(self, method, request_serializer=None,
                     response_deserializer=None):
        return _MethodStub(self, method, 'stream_unary',
                           request_serializer, response_deserializer)

    def stream_stream(self, method, request_serializer=None,
                      response_deserializer=None):
        return _MethodStub(self, method, 'stream_stream',
                           request_serializer, response_deserializer)

    def __repr__(self):
        return "Channel('{}')".format(self._target)


class _MethodStub:
    def __init__(self, channel, method, kind,
                 request_serializer=None, response_deserializer=None):
        self._channel = channel
        self._method = method
        self._kind = kind
        self._request_serializer = request_serializer
        self._response_deserializer = response_deserializer

    def __call__(self, request, timeout=None, metadata=None,
                 credentials=None, wait_for_ready=None, compression=None):
        if self._kind == 'unary_unary':
            return _invoke_unary_unary(self, request)
        raise RpcError(
            "gRPC call to '{}' failed: network unavailable on "
            "bare-metal NexusAI OS".format(self._method))

    def with_call(self, request, **kwargs):
        result = self(request, **kwargs)
        return result, CallContext()

    def future(self, request, **kwargs):
        fut = Future()
        try:
            fut.set_result(self(request, **kwargs))
        except Exception as exc:
            fut.set_exception(exc)
        return fut


# ─── Channel factories ────────────────────────────────────────────────────────

def insecure_channel(target, options=None, compression=None,
                     interceptors=None):
    return Channel(target, options=options)

def secure_channel(target, credentials, options=None, compression=None,
                   interceptors=None):
    return Channel(target, credentials=credentials, options=options)

def local_channel(target, options=None, channel_credentials=None,
                  interceptors=None):
    return Channel(target, options=options)


# ─── Server ──────────────────────────────────────────────────────────────────

class Server:
    def __init__(self, thread_pool=None, handlers=None, interceptors=None,
                 options=None, maximum_concurrent_rpcs=None, compression=None):
        self._handlers    = _blist(handlers or [])
        self._interceptors= _blist(interceptors or [])
        self._options     = _blist(options or [])

    def add_generic_rpc_handlers(self, handlers):
        self._handlers.extend(handlers)

    def add_insecure_port(self, address):
        raise NotImplementedError(
            "gRPC server listen unavailable on bare-metal NexusAI OS")

    def add_secure_port(self, address, credentials):
        raise NotImplementedError(
            "gRPC server listen unavailable on bare-metal NexusAI OS")

    def start(self):
        raise NotImplementedError("gRPC server unavailable on bare-metal NexusAI OS")

    def stop(self, grace=None): pass
    def wait_for_termination(self, timeout=None): pass
    def __enter__(self): return self
    def __exit__(self, *_): self.stop()


def server(thread_pool=None, handlers=None, interceptors=None,
           options=None, maximum_concurrent_rpcs=None, compression=None):
    return Server(thread_pool, handlers, interceptors, options,
                  maximum_concurrent_rpcs, compression)


# ─── Service RPC descriptors ─────────────────────────────────────────────────

class MethodDescriptor:
    def __init__(self, name='', full_name='', index=0, containing_service=None,
                 input_type=None, output_type=None, client_streaming=False,
                 server_streaming=False):
        self.name              = name
        self.full_name         = full_name
        self.input_type        = input_type
        self.output_type       = output_type
        self.client_streaming  = client_streaming
        self.server_streaming  = server_streaming


class ServiceRpcHandlers:
    def service_name(self):    return ''
    def service_methods(self): return {}


class HandlerCallDetails:
    def __init__(self, method='', invocation_metadata=None):
        self.method              = method
        self.invocation_metadata = invocation_metadata or []


# ─── Interceptors ────────────────────────────────────────────────────────────

class UnaryUnaryClientInterceptor:
    def intercept_unary_unary(self, continuation, client_call_details, request):
        return continuation(client_call_details, request)

class UnaryStreamClientInterceptor:
    def intercept_unary_stream(self, continuation, client_call_details, request):
        return continuation(client_call_details, request)

class StreamUnaryClientInterceptor:
    def intercept_stream_unary(self, continuation, client_call_details, iterator):
        return continuation(client_call_details, iterator)

class StreamStreamClientInterceptor:
    def intercept_stream_stream(self, continuation, client_call_details, iterator):
        return continuation(client_call_details, iterator)

class ClientCallDetails:
    def __init__(self, method='', timeout=None, metadata=None, credentials=None):
        self.method      = method
        self.timeout     = timeout
        self.metadata    = metadata or []
        self.credentials = credentials

class ServerInterceptor:
    def intercept_service(self, continuation, handler_call_details):
        return continuation(handler_call_details)


def intercept_channel(channel, *interceptors):
    return channel   # pass-through on bare metal


# ─── Utility ─────────────────────────────────────────────────────────────────

def channel_ready_future(channel):
    return Future(exception=RpcError("Channel not ready (no network)"))


def _invoke_unary_unary(stub, request):
    if _root_os is None or not hasattr(_root_os, 'shell'):
        raise RpcError(
            "gRPC call to '{}' failed: network unavailable on "
            "bare-metal NexusAI OS".format(stub._method))

    payload = request
    if stub._request_serializer is not None:
        payload = stub._request_serializer(request)
    if isinstance(payload, str):
        payload = payload.encode('utf-8')
    if not isinstance(payload, (bytes, bytearray)):
        raise TypeError('gRPC request must serialize to bytes')

    _root_os.write_file(_REQ_PATH, payload)
    resp = _root_os.shell(
        'grpc call {} {} {} {}'.format(
            stub._channel._target, stub._method, _REQ_PATH, _RESP_PATH))

    if isinstance(resp, bytes):
        resp = resp.decode('utf-8', 'replace')
    text = (resp or '').strip()
    if not text.startswith('grpc call: ok'):
        code = StatusCode.UNAVAILABLE
        marker = 'remote status='
        pos = text.find(marker)
        if pos >= 0:
            tail = text[pos + len(marker):]
            digits = ''
            for ch in tail:
                if '0' <= ch <= '9':
                    digits += ch
                else:
                    break
            if digits:
                code = _status_from_int(int(digits))
        raise RpcError(code, text or 'grpc call failed')

    result = _root_os.read_file(_RESP_PATH, 65535)
    if stub._response_deserializer is not None:
        return stub._response_deserializer(result)
    return result


def _status_from_int(code):
    for item in (
        StatusCode.OK,
        StatusCode.CANCELLED,
        StatusCode.UNKNOWN,
        StatusCode.INVALID_ARGUMENT,
        StatusCode.DEADLINE_EXCEEDED,
        StatusCode.NOT_FOUND,
        StatusCode.ALREADY_EXISTS,
        StatusCode.PERMISSION_DENIED,
        StatusCode.RESOURCE_EXHAUSTED,
        StatusCode.FAILED_PRECONDITION,
        StatusCode.ABORTED,
        StatusCode.OUT_OF_RANGE,
        StatusCode.UNIMPLEMENTED,
        StatusCode.INTERNAL,
        StatusCode.UNAVAILABLE,
        StatusCode.DATA_LOSS,
        StatusCode.UNAUTHENTICATED,
    ):
        if item.value[0] == code:
            return item
    return StatusCode.UNKNOWN

def experimental_wait_for_channel_ready(channel, timeout=None):
    raise RpcError("Channel not ready: network unavailable on bare-metal NexusAI OS")

def unary_unary_rpc_method_handler(behavior, request_deserializer=None,
                                   response_serializer=None):
    class _H:
        def __init__(self, fn):
            self.request_streaming  = False
            self.response_streaming = False
            self.unary_unary        = fn
            self.unary_stream       = None
            self.stream_unary       = None
            self.stream_stream      = None
    return _H(behavior)

def unary_stream_rpc_method_handler(behavior, **kwargs):
    class _H:
        def __init__(self, fn):
            self.request_streaming  = False
            self.response_streaming = True
            self.unary_unary        = None
            self.unary_stream       = fn
            self.stream_unary       = None
            self.stream_stream      = None
    return _H(behavior)

def stream_unary_rpc_method_handler(behavior, **kwargs):
    class _H:
        request_streaming  = True
        response_streaming = False
        unary_unary        = None
        unary_stream       = None
        stream_unary       = behavior
        stream_stream      = None
    return _H()

def stream_stream_rpc_method_handler(behavior, **kwargs):
    class _H:
        request_streaming  = True
        response_streaming = True
        unary_unary        = None
        unary_stream       = None
        stream_unary       = None
        stream_stream      = behavior
    return _H()

def method_service_handler(methods_and_handlers):
    return methods_and_handlers


# ─── Version info ────────────────────────────────────────────────────────────

__version__ = '1.59.0'
