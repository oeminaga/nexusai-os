# botocore -- lightweight NexusAI OS stub for MicroPython bare-metal
# Provides: session, client stubs matching the botocore / boto3 API surface.
# All network operations raise NotImplementedError.
# Useful for writing code that builds request payloads / parses responses
# offline, or for unit-testing without AWS connectivity.
# Constraints: no @property, no set(), no collections, no networking

_bstr        = str
_blist       = list
_blen        = len
_bdict       = dict
_bisinstance = isinstance

# ─── Exceptions ──────────────────────────────────────────────────────────────

class BotocoreError(Exception):          pass
class ClientError(BotocoreError):
    def __init__(self, error_response, operation_name):
        self.response       = _bdict(error_response)
        self.operation_name = operation_name
        code = error_response.get('Error', {}).get('Code', 'Unknown')
        msg  = error_response.get('Error', {}).get('Message', '')
        super().__init__(
            'An error occurred ({}) when calling the {} operation: {}'.format(
                code, operation_name, msg))
class NoCredentialsError(BotocoreError):  pass
class PartialCredentialsError(BotocoreError): pass
class EndpointConnectionError(BotocoreError): pass
class ReadTimeoutError(BotocoreError):    pass
class ConnectTimeoutError(BotocoreError): pass
class WaiterError(BotocoreError):         pass
class ParamValidationError(BotocoreError): pass
class DataNotFoundError(BotocoreError):   pass

class exceptions:
    BotocoreError           = BotocoreError
    ClientError             = ClientError
    NoCredentialsError      = NoCredentialsError
    PartialCredentialsError = PartialCredentialsError
    EndpointConnectionError = EndpointConnectionError
    ReadTimeoutError        = ReadTimeoutError
    ConnectTimeoutError     = ConnectTimeoutError
    WaiterError             = WaiterError
    ParamValidationError    = ParamValidationError
    DataNotFoundError       = DataNotFoundError


# ─── Credentials ─────────────────────────────────────────────────────────────

class Credentials:
    def __init__(self, access_key='', secret_key='', token=None,
                 method='explicit'):
        self.access_key = access_key
        self.secret_key = secret_key
        self.token      = token
        self.method     = method

    def get_frozen_credentials(self):
        return self

    def __repr__(self):
        return 'Credentials(access_key="{}", method="{}")'.format(
            self.access_key[:4] + '****' if self.access_key else '', self.method)


# ─── Config ──────────────────────────────────────────────────────────────────

class Config:
    def __init__(self, region_name=None, signature_version=None,
                 user_agent=None, connect_timeout=60, read_timeout=60,
                 max_pool_connections=10, retries=None,
                 s3=None, proxies=None, parameter_validation=True,
                 inject_host_prefix=True, use_dualstack_endpoint=False,
                 use_fips_endpoint=False, **kwargs):
        self.region_name          = region_name
        self.signature_version    = signature_version
        self.connect_timeout      = connect_timeout
        self.read_timeout         = read_timeout
        self.retries              = _bdict(retries or {'max_attempts': 3})
        self.s3                   = s3 or {}
        self.parameter_validation = parameter_validation
        self._extra               = _bdict(kwargs)

    def merge(self, other):
        c = Config(
            region_name       = other.region_name or self.region_name,
            signature_version = other.signature_version or self.signature_version,
            connect_timeout   = other.connect_timeout,
            read_timeout      = other.read_timeout)
        return c


# ─── Parsers (request/response building helpers — no I/O) ────────────────────

class _ParamSerializer:
    """Serialize a dict of params into a query string or JSON body."""

    def serialize_to_request(self, params, operation_model):
        return {'method': 'POST', 'url': '', 'headers': {}, 'body': params}

    def _serialize_type_map(self, d):
        return _bdict(d)

    def _serialize_type_list(self, lst):
        return _blist(lst)


class _RawParser:
    def parse(self, response, shape):
        return _bdict(response or {})


# ─── Stub HTTP response ───────────────────────────────────────────────────────

class _HTTPResponse:
    def __init__(self, status_code=200, headers=None, body=b''):
        self.status_code = status_code
        self.headers     = _bdict(headers or {})
        self.body        = body

    def read(self): return self.body

    def __repr__(self):
        return '_HTTPResponse(status={})'.format(self.status_code)


# ─── Service client stub ─────────────────────────────────────────────────────

class BaseClient:
    """Base class for all AWS service client stubs."""
    _service_model = 'unknown'

    def __init__(self, service_name, region_name='us-east-1',
                 api_version=None, use_ssl=True, verify=None,
                 endpoint_url=None, aws_access_key_id=None,
                 aws_secret_access_key=None, aws_session_token=None,
                 config=None):
        self._service_name      = _bstr(service_name)
        self.meta               = _ClientMeta(region_name, endpoint_url)
        self._credentials       = Credentials(
            access_key = aws_access_key_id or '',
            secret_key = aws_secret_access_key or '')
        self._config            = config or Config(region_name=region_name)
        self._endpoint          = endpoint_url or \
            'https://{}.{}.amazonaws.com'.format(service_name, region_name)

    def _make_api_call(self, operation_name, api_params):
        raise EndpointConnectionError(
            "Cannot connect to '{}' endpoint: network unavailable on "
            "bare-metal NexusAI OS.".format(self._endpoint))

    def get_waiter(self, waiter_name):
        return _Waiter(waiter_name)

    def get_paginator(self, operation_name):
        return _Paginator(operation_name)

    def can_paginate(self, operation_name): return False

    def __repr__(self):
        return "{}(region='{}')".format(
            self.__class__.__name__, self.meta.region_name)


class _ClientMeta:
    def __init__(self, region_name='us-east-1', endpoint_url=None):
        self.region_name  = region_name
        self.endpoint_url = endpoint_url


class _Waiter:
    def __init__(self, name):
        self.name = name
    def wait(self, **kwargs):
        raise NotImplementedError(
            "Waiter '{}' requires network on bare-metal NexusAI OS".format(self.name))


class _Paginator:
    def __init__(self, operation):
        self._op = operation
    def paginate(self, **kwargs):
        raise NotImplementedError(
            "Paginator '{}' requires network on bare-metal NexusAI OS".format(
                self._op))


# ─── Common service clients ──────────────────────────────────────────────────

class S3Client(BaseClient):
    def __init__(self, **kw): super().__init__('s3', **kw)
    def list_buckets(self, **k):         return self._make_api_call('ListBuckets', k)
    def get_object(self, **k):           return self._make_api_call('GetObject', k)
    def put_object(self, **k):           return self._make_api_call('PutObject', k)
    def delete_object(self, **k):        return self._make_api_call('DeleteObject', k)
    def list_objects_v2(self, **k):      return self._make_api_call('ListObjectsV2', k)
    def copy_object(self, **k):          return self._make_api_call('CopyObject', k)
    def create_bucket(self, **k):        return self._make_api_call('CreateBucket', k)
    def delete_bucket(self, **k):        return self._make_api_call('DeleteBucket', k)
    def generate_presigned_url(self, op, Params=None, ExpiresIn=3600, **k):
        raise NotImplementedError("Presigned URL generation requires AWS credentials on bare-metal NexusAI OS")

class EC2Client(BaseClient):
    def __init__(self, **kw): super().__init__('ec2', **kw)
    def describe_instances(self, **k):   return self._make_api_call('DescribeInstances', k)
    def run_instances(self, **k):        return self._make_api_call('RunInstances', k)
    def terminate_instances(self, **k):  return self._make_api_call('TerminateInstances', k)
    def describe_vpcs(self, **k):        return self._make_api_call('DescribeVpcs', k)

class LambdaClient(BaseClient):
    def __init__(self, **kw): super().__init__('lambda', **kw)
    def invoke(self, **k):               return self._make_api_call('Invoke', k)
    def list_functions(self, **k):       return self._make_api_call('ListFunctions', k)
    def create_function(self, **k):      return self._make_api_call('CreateFunction', k)
    def delete_function(self, **k):      return self._make_api_call('DeleteFunction', k)

class DynamoDBClient(BaseClient):
    def __init__(self, **kw): super().__init__('dynamodb', **kw)
    def get_item(self, **k):             return self._make_api_call('GetItem', k)
    def put_item(self, **k):             return self._make_api_call('PutItem', k)
    def delete_item(self, **k):          return self._make_api_call('DeleteItem', k)
    def query(self, **k):                return self._make_api_call('Query', k)
    def scan(self, **k):                 return self._make_api_call('Scan', k)
    def list_tables(self, **k):          return self._make_api_call('ListTables', k)

class SNSClient(BaseClient):
    def __init__(self, **kw): super().__init__('sns', **kw)
    def publish(self, **k):              return self._make_api_call('Publish', k)
    def list_topics(self, **k):          return self._make_api_call('ListTopics', k)

class SQSClient(BaseClient):
    def __init__(self, **kw): super().__init__('sqs', **kw)
    def send_message(self, **k):         return self._make_api_call('SendMessage', k)
    def receive_message(self, **k):      return self._make_api_call('ReceiveMessage', k)
    def delete_message(self, **k):       return self._make_api_call('DeleteMessage', k)

class IAMClient(BaseClient):
    def __init__(self, **kw): super().__init__('iam', **kw)
    def list_users(self, **k):           return self._make_api_call('ListUsers', k)
    def list_roles(self, **k):           return self._make_api_call('ListRoles', k)

class STSClient(BaseClient):
    def __init__(self, **kw): super().__init__('sts', **kw)
    def get_caller_identity(self, **k):  return self._make_api_call('GetCallerIdentity', k)
    def assume_role(self, **k):          return self._make_api_call('AssumeRole', k)

class BedrockRuntimeClient(BaseClient):
    def __init__(self, **kw): super().__init__('bedrock-runtime', **kw)
    def invoke_model(self, **k):         return self._make_api_call('InvokeModel', k)

# Service name → client class mapping for Session.client()
_SERVICE_MAP = {
    's3':              S3Client,
    'ec2':             EC2Client,
    'lambda':          LambdaClient,
    'dynamodb':        DynamoDBClient,
    'sns':             SNSClient,
    'sqs':             SQSClient,
    'iam':             IAMClient,
    'sts':             STSClient,
    'bedrock-runtime': BedrockRuntimeClient,
}


# ─── Session ──────────────────────────────────────────────────────────────────

class Session:
    def __init__(self, aws_access_key_id=None, aws_secret_access_key=None,
                 aws_session_token=None, region_name=None, profile_name=None,
                 botocore_session=None):
        self._access_key  = aws_access_key_id or ''
        self._secret_key  = aws_secret_access_key or ''
        self._token       = aws_session_token
        self.region_name  = region_name or 'us-east-1'
        self.profile_name = profile_name

    def client(self, service_name, region_name=None, api_version=None,
               use_ssl=True, verify=None, endpoint_url=None,
               aws_access_key_id=None, aws_secret_access_key=None,
               aws_session_token=None, config=None):
        region = region_name or self.region_name
        cls = _SERVICE_MAP.get(_bstr(service_name), BaseClient)
        if cls is BaseClient:
            obj = BaseClient(service_name, region_name=region,
                             endpoint_url=endpoint_url, config=config)
        else:
            obj = cls(region_name=region, endpoint_url=endpoint_url,
                      config=config)
        return obj

    def resource(self, service_name, **kwargs):
        raise NotImplementedError(
            "boto3 resources unavailable on bare-metal NexusAI OS; use client()")

    def get_credentials(self):
        return Credentials(self._access_key, self._secret_key, self._token)

    def get_available_services(self):
        return _blist(_SERVICE_MAP.keys())

    def __repr__(self):
        return "Session(region='{}')".format(self.region_name)


# ─── Top-level helper (mirrors boto3.client) ─────────────────────────────────

_default_session = Session()

def client(service_name, **kwargs):
    return _default_session.client(service_name, **kwargs)

def session():
    return Session()

# ─── Data helpers (no I/O) ───────────────────────────────────────────────────

def serialize_param(value):
    """Convert a Python value into an AWS-style DynamoDB attribute map."""
    if value is None:
        return {'NULL': True}
    if _bisinstance(value, _bstr):
        return {'S': value}
    if _bisinstance(value, bool):
        return {'BOOL': value}
    if _bisinstance(value, int):
        return {'N': _bstr(value)}
    if _bisinstance(value, float):
        return {'N': _bstr(value)}
    if _bisinstance(value, (list, tuple)):
        return {'L': [serialize_param(v) for v in value]}
    if _bisinstance(value, _bdict):
        return {'M': {k: serialize_param(v) for k, v in value.items()}}
    return {'S': _bstr(value)}

def deserialize_param(attr):
    """Reverse of serialize_param."""
    if 'S'    in attr: return attr['S']
    if 'N'    in attr:
        v = attr['N']
        try:    return int(v)
        except: return float(v)
    if 'BOOL' in attr: return attr['BOOL']
    if 'L'    in attr: return [deserialize_param(x) for x in attr['L']]
    if 'M'    in attr: return {k: deserialize_param(v) for k, v in attr['M'].items()}
    if 'NULL' in attr: return None
    return None
