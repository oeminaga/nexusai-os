"""
test_botocore.py - NexusAI OS botocore module tests
Tests exception hierarchy, credential handling, DynamoDB attribute helpers,
and verifies that network calls raise EndpointConnectionError.
"""
import botocore

# ── Exception hierarchy ───────────────────────────────────────────────────────
assert issubclass(botocore.ClientError,            botocore.BotocoreError)
assert issubclass(botocore.NoCredentialsError,     botocore.BotocoreError)
assert issubclass(botocore.EndpointConnectionError,botocore.BotocoreError)
assert issubclass(botocore.ReadTimeoutError,       botocore.BotocoreError)

# ClientError formats message correctly
err = botocore.ClientError(
    {'Error': {'Code': 'NoSuchBucket', 'Message': 'The bucket does not exist'}},
    'GetObject')
assert 'NoSuchBucket' in str(err)
assert 'GetObject'     in str(err)
assert err.operation_name == 'GetObject'
assert err.response['Error']['Code'] == 'NoSuchBucket'

# exceptions namespace
assert botocore.exceptions.ClientError is botocore.ClientError
assert botocore.exceptions.NoCredentialsError is botocore.NoCredentialsError

# ── Credentials ───────────────────────────────────────────────────────────────
creds = botocore.Credentials('AKIAIOSFODNN7', 'wJalrXUtnFEMI/K7MDENG', token='tok')
assert creds.access_key == 'AKIAIOSFODNN7'
assert creds.secret_key == 'wJalrXUtnFEMI/K7MDENG'
assert creds.token      == 'tok'
assert creds.method     == 'explicit'
frozen = creds.get_frozen_credentials()
assert frozen.access_key == 'AKIAIOSFODNN7'

# ── Config ────────────────────────────────────────────────────────────────────
cfg = botocore.Config(region_name='us-east-1', connect_timeout=30)
assert cfg.region_name     == 'us-east-1'
assert cfg.connect_timeout == 30
assert 'max_attempts' in cfg.retries

# ── Session.client → network calls raise ─────────────────────────────────────
sess = botocore.Session()
s3 = sess.client('s3')
try:
    s3.list_buckets()
    assert False, "expected EndpointConnectionError"
except botocore.EndpointConnectionError:
    pass

ec2 = sess.client('ec2', region_name='us-west-2')
try:
    ec2.describe_instances()
    assert False, "expected EndpointConnectionError"
except botocore.EndpointConnectionError:
    pass

# ── DynamoDB serialize_param ──────────────────────────────────────────────────
from botocore import serialize_param, deserialize_param

# String
sv = serialize_param("hello")
assert sv == {'S': 'hello'}

# Number
nv = serialize_param(42)
assert nv == {'N': '42'}

nv2 = serialize_param(3.14)
assert nv2['N'] == '3.14'

# Boolean
bv = serialize_param(True)
assert bv == {'BOOL': True}

# None → NULL
null_v = serialize_param(None)
assert null_v == {'NULL': True}

# List
lv = serialize_param([1, 2, 3])
assert lv['L'][0] == {'N': '1'}
assert lv['L'][2] == {'N': '3'}

# Map
mv = serialize_param({'key': 'val'})
assert mv['M']['key'] == {'S': 'val'}

# ── DynamoDB deserialize_param ────────────────────────────────────────────────
assert deserialize_param({'S': 'hello'})  == 'hello'
assert deserialize_param({'N': '7'})      == 7
assert deserialize_param({'BOOL': False}) == False
assert deserialize_param({'NULL': True})  is None
assert deserialize_param({'S': '3.5'})   == '3.5'

nested = deserialize_param({'M': {'a': {'N': '1'}, 'b': {'S': 'x'}}})
assert nested['a'] == 1
assert nested['b'] == 'x'

list_val = deserialize_param({'L': [{'N': '10'}, {'N': '20'}]})
assert list_val == [10, 20]

print("PASS: test_botocore")
