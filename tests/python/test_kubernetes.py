"""
test_kubernetes.py - NexusAI OS kubernetes module tests
Tests model objects, manifest builders, and verifies that API calls
raise ApiException(503) on bare-metal.
"""
import kubernetes
from kubernetes import client, config

# ── V1ObjectMeta ──────────────────────────────────────────────────────────────
meta = client.V1ObjectMeta(name='my-pod', namespace='default',
                            labels={'app': 'test', 'env': 'dev'})
assert meta.name      == 'my-pod'
assert meta.namespace == 'default'
assert meta.labels['app'] == 'test'
assert meta.labels['env'] == 'dev'
assert meta.annotations == {}

d = meta.to_dict()
assert d['name']      == 'my-pod'
assert d['namespace'] == 'default'
assert 'labels' in d

# ── V1Pod ─────────────────────────────────────────────────────────────────────
pod = client.V1Pod(metadata=meta)
assert pod.kind == 'Pod'
assert pod.api_version == 'v1'
assert pod.metadata.name == 'my-pod'

# ── V1Deployment ──────────────────────────────────────────────────────────────
dep_meta = client.V1ObjectMeta(name='my-deploy', namespace='staging')
dep = client.V1Deployment(metadata=dep_meta)
assert dep.kind        == 'Deployment'
assert dep.api_version == 'apps/v1'
assert dep.metadata.name == 'my-deploy'

# ── V1Container / V1EnvVar ────────────────────────────────────────────────────
env = client.V1EnvVar(name='DEBUG', value='true')
assert env.name  == 'DEBUG'
assert env.value == 'true'

container = client.V1Container(
    name='app',
    image='myapp:latest',
    env=[env],
    resources=client.V1ResourceRequirements(
        requests={'cpu': '100m', 'memory': '128Mi'},
        limits={'cpu': '500m', 'memory': '512Mi'}))
assert container.name  == 'app'
assert container.image == 'myapp:latest'
assert len(container.env) == 1
assert container.resources.requests['cpu'] == '100m'

# ── V1ConfigMap ───────────────────────────────────────────────────────────────
cm = client.V1ConfigMap(
    metadata=client.V1ObjectMeta(name='my-config'),
    data={'key1': 'value1', 'key2': 'value2'})
assert cm.kind == 'ConfigMap'
assert cm.data['key1'] == 'value1'

# ── V1Secret ──────────────────────────────────────────────────────────────────
sec = client.V1Secret(
    metadata=client.V1ObjectMeta(name='my-secret'),
    data={'password': 'c2VjcmV0'})
assert sec.kind == 'Secret'
assert sec.type == 'Opaque'
assert sec.data['password'] == 'c2VjcmV0'

# ── Network calls raise ApiException ─────────────────────────────────────────
api = client.CoreV1Api()
try:
    api.list_namespaced_pod('default')
    assert False, "expected ApiException"
except kubernetes.ApiException as e:
    assert e.status == 503

try:
    api.create_namespace(client.V1Namespace())
    assert False, "expected ApiException"
except kubernetes.ApiException:
    pass

apps_api = client.AppsV1Api()
try:
    apps_api.list_namespaced_deployment('default')
    assert False, "expected ApiException"
except kubernetes.ApiException:
    pass

# ── config raises on networking ───────────────────────────────────────────────
try:
    config.load_incluster_config()
    assert False, "expected NotImplementedError"
except NotImplementedError:
    pass

try:
    config.load_kube_config()
    assert False, "expected NotImplementedError"
except NotImplementedError:
    pass

# ── Manifest builders (offline) ───────────────────────────────────────────────
deploy_dict = kubernetes.build_deployment_manifest(
    name='web', namespace='prod', image='nginx:1.25',
    replicas=3, labels={'app': 'web'},
    env_vars={'PORT': '8080'})
assert deploy_dict['kind']                                       == 'Deployment'
assert deploy_dict['apiVersion']                                 == 'apps/v1'
assert deploy_dict['metadata']['name']                          == 'web'
assert deploy_dict['metadata']['namespace']                     == 'prod'
assert deploy_dict['spec']['replicas']                          == 3
assert deploy_dict['spec']['template']['spec']['containers'][0]['image'] == 'nginx:1.25'

svc_dict = kubernetes.build_service_manifest(
    name='web-svc', namespace='prod', port=80, target_port=8080,
    service_type='ClusterIP')
assert svc_dict['kind']               == 'Service'
assert svc_dict['spec']['type']       == 'ClusterIP'
assert svc_dict['spec']['ports'][0]['port'] == 80

# ── Watch ─────────────────────────────────────────────────────────────────────
w = client.Watch()
try:
    next(iter(w.stream(lambda *a, **kw: None)))
    assert False, "expected NotImplementedError"
except NotImplementedError:
    pass

print("PASS: test_kubernetes")
