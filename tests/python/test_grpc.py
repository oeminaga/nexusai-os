"""
test_grpc.py - NexusAI OS grpc module tests
Tests StatusCode enum, credential factories, and verifies that channel/RPC
calls raise appropriate errors on bare-metal.
"""
import grpc

# ── StatusCode ────────────────────────────────────────────────────────────────
assert grpc.StatusCode.OK.value[0]            == 0
assert grpc.StatusCode.CANCELLED.value[0]     == 1
assert grpc.StatusCode.UNKNOWN.value[0]       == 2
assert grpc.StatusCode.NOT_FOUND.value[0]     == 5
assert grpc.StatusCode.ALREADY_EXISTS.value[0]== 6
assert grpc.StatusCode.UNAVAILABLE.value[0]   == 14

# name attribute
assert grpc.StatusCode.OK.name == 'OK'
assert grpc.StatusCode.NOT_FOUND.name == 'NOT_FOUND'

# ── RpcError ──────────────────────────────────────────────────────────────────
err = grpc.RpcError(grpc.StatusCode.NOT_FOUND, "Service not found")
assert err.code()    is grpc.StatusCode.NOT_FOUND
assert err.details() == "Service not found"
assert isinstance(err, Exception)

# ── insecure_channel raises on send ──────────────────────────────────────────
ch = grpc.insecure_channel('localhost:50051')
assert ch is not None
try:
    stub_fn = ch.unary_unary('/Service/Method')
    stub_fn(b'request')
    assert False, "expected RpcError"
except grpc.RpcError:
    pass

# ── secure_channel raises on send ────────────────────────────────────────────
credentials = grpc.ssl_channel_credentials()
secure_ch = grpc.secure_channel('example.com:443', credentials)
assert secure_ch is not None
try:
    stub_fn2 = secure_ch.unary_unary('/Service/Method')
    stub_fn2(b'data')
    assert False, "expected RpcError"
except grpc.RpcError:
    pass

# ── Channel.close ─────────────────────────────────────────────────────────────
ch.close()   # should not raise

# ── Server ────────────────────────────────────────────────────────────────────
server = grpc.server(None)
assert server is not None
try:
    server.start()
    assert False, "expected NotImplementedError"
except NotImplementedError:
    pass
server.stop(0)   # should not raise

# ── method handler factories ─────────────────────────────────────────────────
def dummy_handler(req, ctx): return b'ok'

h = grpc.unary_unary_rpc_method_handler(dummy_handler)
assert callable(h.unary_unary)
assert h.unary_unary is dummy_handler

h2 = grpc.unary_stream_rpc_method_handler(dummy_handler)
assert h2.unary_stream is dummy_handler

# ── interceptor base classes importable ──────────────────────────────────────
assert hasattr(grpc, 'ServerInterceptor')
assert hasattr(grpc, 'ClientCallDetails')

# ── Future ────────────────────────────────────────────────────────────────────
f = grpc.Future()
assert not f.done()
f.set_result(b'hello')
assert f.done()
assert f.result() == b'hello'
assert f.exception() is None

f2 = grpc.Future()
try:
    f2.result()
    assert False, "expected FutureNotDoneError"
except grpc.FutureNotDoneError:
    pass

print("PASS: test_grpc")
