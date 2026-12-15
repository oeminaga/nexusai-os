# `kubernetes` — Kubernetes API object model and offline manifest builder (no cluster connectivity)

- **Source:** `micropython_port/kubernetes.py`
- **Import:** `import kubernetes`
- **Native FFI:** none — pure Python
- **Category:** Networking

## Overview

A lightweight, offline subset of the CPython `kubernetes` client library, rewritten for the sandboxed MicroPython VM on bare-metal NexusAI OS. It provides the `V1*` object model (`V1ObjectMeta`, `V1Pod`, `V1Deployment`, `V1Service`, RBAC objects, etc.), `Configuration`, the `client`/`config` namespaces, and pure-Python manifest builders (`build_deployment_manifest`, `build_service_manifest`) for constructing Kubernetes resource dicts without a cluster connection. Every actual network operation — kubeconfig loading, `Watch.stream`, `ApiClient.call_api`, and all API-group methods (`CoreV1Api`, `AppsV1Api`, `BatchV1Api`, `NetworkingV1Api`, `RbacAuthorizationV1Api`, `AutoscalingV2Api`, `StorageV1Api`, `CustomObjectsApi`) — raises `NotImplementedError` or `ApiException(503)` because bare-metal NexusAI OS has no cluster network path. MicroPython constraints noted in the file: no `@property`, no `set()`, no `collections`, no networking.

## Constants and module variables

| Name | Value / Type | Meaning |
| --- | --- | --- |
| `config` | `_Config` instance | Shared config-loader namespace; all its load methods raise `NotImplementedError` (STUB). |
| `client` | class (namespace) | Flat namespace re-exporting `ApiClient`, `Configuration`, all API-group classes, all model classes, and `ApiException`/`ConfigException` — mirrors the CPython `kubernetes.client` package. |

## Exceptions

### `ApiException(status=0, reason=None, body=None, headers=None)`
- **Signature:** `ApiException(status=0, reason=None, body=None, headers=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `status` | int | `0` | HTTP status code of the failed call (stub calls use 503). |
| `reason` | str / None | `None` | Failure reason; stored as `'Unknown'` when falsy. |
| `body` | str / None | `None` | Response body; stored as `''` when falsy. |
| `headers` | dict / None | `None` | Response headers; copied to a plain `dict`. |

- **Returns:** n/a (exception).
- **Errors:** n/a. Message format: `"(<status>) Reason: <reason>\nHTTP response body: <body>"`.

### `ConfigException`
- **Signature:** `ConfigException`
- **Parameters:** None — plain `Exception` subclass.
- **Returns:** n/a.
- **Errors:** n/a. No behavior beyond being raisable; defined for API-structure compatibility.

### `OpenApiException`
- **Signature:** `OpenApiException`
- **Parameters:** None — plain `Exception` subclass.
- **Returns:** n/a.
- **Errors:** n/a. Not referenced elsewhere in the module.

## Classes

### `Configuration`
- **Signature:** `Configuration()`
- **Parameters:** none.
- **Attributes (instance variables, set in `__init__`):**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `host` | str | `'https://localhost'` | API server base URL. |
| `api_key` | dict | `{}` | Map of auth identifier → API key. |
| `api_key_prefix` | dict | `{}` | Map of auth identifier → key scheme prefix. |
| `username` | str | `''` | Basic-auth username. |
| `password` | str | `''` | Basic-auth password. |
| `access_token` | str | `''` | Bearer access token. |
| `ssl_ca_cert` | None | `None` | Path to CA certificate (unused — no TLS I/O in stubs). |
| `cert_file` | None | `None` | Client certificate path (unused). |
| `key_file` | None | `None` | Client key path (unused). |
| `verify_ssl` | bool | `True` | SSL verification toggle (inert in stubs). |
| `debug` | bool | `False` | Debug logging toggle. |
| `safe_chars_for_path_param` | str | `''` | Extra chars left unquoted in path params. |
| `retries` | None | `None` | Retry count (unused). |
| `_default` | None | `None` | Private default-configuration slot. |

#### `get_api_key_with_prefix(identifier)`
- **Signature:** `get_api_key_with_prefix(identifier)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `identifier` | str | — | Auth identifier key in `api_key`/`api_key_prefix`. |

- **Returns:** `str` — `"<prefix> <key>"` if a key exists (prefix defaults to `'Bearer'`), else `''`.
- **Errors:** returns `''` when no key is registered for `identifier`.

#### `__repr__()`
- **Signature:** `__repr__()`
- **Parameters:** none.
- **Returns:** `str` — `Configuration(host="<host>")`.
- **Errors:** none.

### `V1ObjectMeta`
- **Signature:** `V1ObjectMeta(name=None, namespace='default', labels=None, annotations=None, uid=None, resource_version=None, generation=None, creation_timestamp=None, deletion_timestamp=None, finalizers=None, owner_references=None, **kwargs)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `name` | str / None | `None` | Object name. |
| `namespace` | str | `'default'` | Namespace. |
| `labels` | dict / None | `{}` | Copied to a plain `dict`. |
| `annotations` | dict / None | `{}` | Copied to a plain `dict`. |
| `uid` | str / None | `None` | Server-assigned UID. |
| `resource_version` | str / int / None | `None` | Resource version. |
| `generation` | int / None | `None` | Generation counter. |
| `creation_timestamp` | str / None | `None` | Creation time. |
| `deletion_timestamp` | str / None | `None` | Deletion time. |
| `finalizers` | list / None | `[]` | Copied to a plain `list`. |
| `owner_references` | list / None | `[]` | Copied to a plain `list`. |
| `**kwargs` | — | — | Extra fields, stored in private `_extra` dict. |

#### `to_dict()`
- **Signature:** `to_dict()`
- **Parameters:** none.
- **Returns:** `dict` with `name`, `namespace`, plus `labels`, `annotations`, `uid` only when truthy.
- **Errors:** none. Divergence: omits empty/zero fields rather than serializing them, and drops everything except the five listed keys.

#### `__repr__()`
- **Signature:** `__repr__()`
- **Parameters:** none.
- **Returns:** `str` — `V1ObjectMeta(name="<name>", namespace="<namespace>")`.

### `V1Pod`
- **Signature:** `V1Pod(metadata=None, spec=None, status=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `metadata` | `V1ObjectMeta` / None | `None` | Object metadata. |
| `spec` | dict / None | `None` | Pod spec. |
| `status` | dict / None | `None` | Pod status. |

- **Attributes:** `api_version = 'v1'` (instance), class `kind = 'Pod'`; assigns `metadata`, `spec`, `status` verbatim.
- **Errors:** none. Inherits `to_dict()`/`__repr__()` from the private `_K8sObject` base: `to_dict()` emits `apiVersion`, `kind`, and non-empty `metadata`/`spec`/`status`.

### `V1PodList`
- **Signature:** `V1PodList(items=None, metadata=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `items` | list / None | `[]` | Copied to a plain `list`. |
| `metadata` | `V1ObjectMeta` / None | `None` | List metadata. |

- **Attributes:** `api_version = 'v1'`, class `kind = 'PodList'`. Inherits `_K8sObject.to_dict()` (note: `to_dict()` does not serialize `items` — divergence).

### `V1Service`
- **Signature:** `V1Service(metadata=None, spec=None, status=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `metadata` | `V1ObjectMeta` / None | `None` | Object metadata. |
| `spec` | dict / None | `None` | Service spec. |
| `status` | dict / None | `None` | Service status. |

- **Attributes:** `api_version = 'v1'`, class `kind = 'Service'`. Inherits `_K8sObject.to_dict()`/`__repr__()`.

### `V1ServiceList`
- **Signature:** `V1ServiceList(items=None, metadata=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `items` | list / None | `[]` | Copied to a plain `list`. |
| `metadata` | `V1ObjectMeta` / None | `None` | List metadata. |

- **Attributes:** `api_version = 'v1'`, class `kind = 'ServiceList'`. Inherits `_K8sObject.to_dict()`.

### `V1Deployment`
- **Signature:** `V1Deployment(metadata=None, spec=None, status=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `metadata` | `V1ObjectMeta` / None | `None` | Object metadata. |
| `spec` | dict / None | `None` | Deployment spec. |
| `status` | dict / None | `None` | Deployment status. |

- **Attributes:** class-level `api_version = 'apps/v1'`, `kind = 'Deployment'` (no instance override). Inherits `_K8sObject.to_dict()`/`__repr__()`.

### `V1DeploymentList`
- **Signature:** `V1DeploymentList(items=None, metadata=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `items` | list / None | `[]` | Copied to a plain `list`. |
| `metadata` | `V1ObjectMeta` / None | `None` | List metadata. |

- **Attributes:** `api_version = 'apps/v1'`, `kind = 'DeploymentList'`. Inherits `_K8sObject.to_dict()`.

### `V1ConfigMap`
- **Signature:** `V1ConfigMap(metadata=None, data=None, binary_data=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `metadata` | `V1ObjectMeta` / None | `None` | Object metadata. |
| `data` | dict / None | `{}` | String key/value pairs. |
| `binary_data` | dict / None | `{}` | Binary key/value pairs. |

- **Attributes:** `api_version = 'v1'`, class `kind = 'ConfigMap'`. Inherits `_K8sObject.to_dict()`.

### `V1Secret`
- **Signature:** `V1Secret(metadata=None, data=None, string_data=None, type='Opaque')`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `metadata` | `V1ObjectMeta` / None | `None` | Object metadata. |
| `data` | dict / None | `{}` | Base64-encoded secret entries. |
| `string_data` | dict / None | `{}` | Plain-string write-only entries. |
| `type` | str | `'Opaque'` | Kubernetes secret type. |

- **Attributes:** `api_version = 'v1'`, class `kind = 'Secret'`. Inherits `_K8sObject.to_dict()`.

### `V1Namespace`
- **Signature:** `V1Namespace(metadata=None, spec=None, status=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `metadata` | `V1ObjectMeta` / None | `None` | Object metadata. |
| `spec` | dict / None | `None` | Namespace spec. |
| `status` | dict / None | `None` | Namespace status. |

- **Attributes:** `api_version = 'v1'`, class `kind = 'Namespace'`. Inherits `_K8sObject.to_dict()`/`__repr__()`.

### `V1Node`
- **Signature:** `V1Node(metadata=None, spec=None, status=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `metadata` | `V1ObjectMeta` / None | `None` | Object metadata. |
| `spec` | dict / None | `None` | Node spec. |
| `status` | dict / None | `None` | Node status. |

- **Attributes:** `api_version = 'v1'`, class `kind = 'Node'`. Inherits `_K8sObject.to_dict()`/`__repr__()`.

### `V1PersistentVolumeClaim`
- **Signature:** `V1PersistentVolumeClaim(metadata=None, spec=None, status=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `metadata` | `V1ObjectMeta` / None | `None` | Object metadata. |
| `spec` | dict / None | `None` | PVC spec (access modes, resources, selector). |
| `status` | dict / None | `None` | PVC status. |

- **Attributes:** `api_version = 'v1'`, class `kind = 'PersistentVolumeClaim'`. Inherits `_K8sObject.to_dict()`/`__repr__()`.

### `V1StatefulSet`
- **Signature:** `V1StatefulSet(metadata=None, spec=None, status=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `metadata` | `V1ObjectMeta` / None | `None` | Object metadata. |
| `spec` | dict / None | `None` | StatefulSet spec. |
| `status` | dict / None | `None` | StatefulSet status. |

- **Attributes:** `api_version = 'apps/v1'`, `kind = 'StatefulSet'`. Inherits `_K8sObject.to_dict()`/`__repr__()`.

### `V1DaemonSet`
- **Signature:** `V1DaemonSet(metadata=None, spec=None, status=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `metadata` | `V1ObjectMeta` / None | `None` | Object metadata. |
| `spec` | dict / None | `None` | DaemonSet spec. |
| `status` | dict / None | `None` | DaemonSet status. |

- **Attributes:** `api_version = 'apps/v1'`, `kind = 'DaemonSet'`. Inherits `_K8sObject.to_dict()`/`__repr__()`.

### `V1Job`
- **Signature:** `V1Job(metadata=None, spec=None, status=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `metadata` | `V1ObjectMeta` / None | `None` | Object metadata. |
| `spec` | dict / None | `None` | Job spec. |
| `status` | dict / None | `None` | Job status. |

- **Attributes:** `api_version = 'batch/v1'`, `kind = 'Job'`. Inherits `_K8sObject.to_dict()`/`__repr__()`.

### `V1CronJob`
- **Signature:** `V1CronJob(metadata=None, spec=None, status=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `metadata` | `V1ObjectMeta` / None | `None` | Object metadata. |
| `spec` | dict / None | `None` | CronJob spec (schedule, job template). |
| `status` | dict / None | `None` | CronJob status. |

- **Attributes:** `api_version = 'batch/v1'`, `kind = 'CronJob'`. Inherits `_K8sObject.to_dict()`/`__repr__()`.

### `V1Ingress`
- **Signature:** `V1Ingress(metadata=None, spec=None, status=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `metadata` | `V1ObjectMeta` / None | `None` | Object metadata. |
| `spec` | dict / None | `None` | Ingress rules/backend spec. |
| `status` | dict / None | `None` | Ingress status. |

- **Attributes:** `api_version = 'networking.k8s.io/v1'`, `kind = 'Ingress'`. Inherits `_K8sObject.to_dict()`/`__repr__()`.

### `V1ServiceAccount`
- **Signature:** `V1ServiceAccount(metadata=None, secrets=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `metadata` | `V1ObjectMeta` / None | `None` | Object metadata. |
| `secrets` | list / None | `[]` | Copied to a plain `list`. |

- **Attributes:** `api_version = 'v1'`, class `kind = 'ServiceAccount'`. Inherits `_K8sObject.to_dict()`.

### `V1Role`
- **Signature:** `V1Role(metadata=None, rules=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `metadata` | `V1ObjectMeta` / None | `None` | Object metadata. |
| `rules` | list / None | `[]` | RBAC policy rules. |

- **Attributes:** `api_version = 'rbac.authorization.k8s.io/v1'`, `kind = 'Role'`. Inherits `_K8sObject.to_dict()`.

### `V1RoleBinding`
- **Signature:** `V1RoleBinding(metadata=None, subjects=None, role_ref=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `metadata` | `V1ObjectMeta` / None | `None` | Object metadata. |
| `subjects` | list / None | `[]` | Copied to a plain `list`. |
| `role_ref` | dict / None | `None` | Reference to the bound Role. |

- **Attributes:** `api_version = 'rbac.authorization.k8s.io/v1'`, `kind = 'RoleBinding'`. Inherits `_K8sObject.to_dict()`.

### `V1ClusterRole`
- **Signature:** `V1ClusterRole(metadata=None, rules=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `metadata` | `V1ObjectMeta` / None | `None` | Object metadata. |
| `rules` | list / None | `[]` | RBAC policy rules. |

- **Attributes:** `api_version = 'rbac.authorization.k8s.io/v1'`, `kind = 'ClusterRole'`. Inherits `_K8sObject.to_dict()`.

### `V1ClusterRoleBinding`
- **Signature:** `V1ClusterRoleBinding(metadata=None, subjects=None, role_ref=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `metadata` | `V1ObjectMeta` / None | `None` | Object metadata. |
| `subjects` | list / None | `[]` | Copied to a plain `list`. |
| `role_ref` | dict / None | `None` | Reference to the bound ClusterRole. |

- **Attributes:** `api_version = 'rbac.authorization.k8s.io/v1'`, `kind = 'ClusterRoleBinding'`. Inherits `_K8sObject.to_dict()`.

### `V1HorizontalPodAutoscaler`
- **Signature:** `V1HorizontalPodAutoscaler(metadata=None, spec=None, status=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `metadata` | `V1ObjectMeta` / None | `None` | Object metadata. |
| `spec` | dict / None | `None` | HPA scale-target and metric spec. |
| `status` | dict / None | `None` | HPA status. |

- **Attributes:** `api_version = 'autoscaling/v2'`, `kind = 'HorizontalPodAutoscaler'`. Inherits `_K8sObject.to_dict()`/`__repr__()`.

### `V1ResourceRequirements`
- **Signature:** `V1ResourceRequirements(limits=None, requests=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `limits` | dict / None | `{}` | Resource limits, e.g. `{'cpu': '500m', 'memory': '512Mi'}`. |
| `requests` | dict / None | `{}` | Resource requests, e.g. `{'cpu': '100m', 'memory': '128Mi'}`. |

- **Returns:** instance with `limits` and `requests` dicts. Note: does **not** inherit `_K8sObject`; has no `to_dict()`.

### `V1Container`
- **Signature:** `V1Container(name='', image='', command=None, args=None, env=None, ports=None, resources=None, volume_mounts=None, image_pull_policy='IfNotPresent', **kwargs)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `name` | str | `''` | Container name (coerced to `str`). |
| `image` | str | `''` | Container image reference. |
| `command` | list / None | `[]` | Entrypoint override. |
| `args` | list / None | `[]` | Arguments. |
| `env` | list / None | `[]` | `V1EnvVar` list. |
| `ports` | list / None | `[]` | `V1ContainerPort` list. |
| `resources` | `V1ResourceRequirements` / None | `V1ResourceRequirements()` | Resource requests/limits. |
| `volume_mounts` | list / None | `[]` | Volume mount list. |
| `image_pull_policy` | str | `'IfNotPresent'` | Pull policy (`Always` / `IfNotPresent` / `Never`). |
| `**kwargs` | — | — | Silently dropped (not stored). |

- **Errors:** none. No `to_dict()`.

### `V1EnvVar`
- **Signature:** `V1EnvVar(name='', value=None, value_from=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `name` | str | `''` | Variable name (coerced to `str`). |
| `value` | any | `None` | Literal value. |
| `value_from` | any / None | `None` | FieldRef/secretKeyRef-style source object. |

- **Errors:** none. No `to_dict()`.

### `V1ContainerPort`
- **Signature:** `V1ContainerPort(container_port=80, name=None, protocol='TCP')`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `container_port` | int | `80` | Port number exposed by the container. |
| `name` | str / None | `None` | Port name. |
| `protocol` | str | `'TCP'` | Transport protocol (`TCP` / `UDP` / `SCTP`). |

- **Errors:** none. No `to_dict()`.

### `Watch`
- **Signature:** `Watch()` (no constructor parameters)
- **Parameters:** none.

#### `stream(func, *args, **kwargs)`
- **Signature:** `stream(func, *args, **kwargs)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `func` | callable | — | API function to watch (never invoked). |
| `*args, **kwargs` | — | — | Passed-through args (never used). |

- **Returns:** nothing.
- **Errors:** always raises `NotImplementedError` ("Watch stream requires network access unavailable on bare-metal NexusAI OS."). **STUB.**

#### `stop()`
- **Signature:** `stop()`
- **Parameters:** none.
- **Returns:** `None`. No-op.

#### `__enter__()` / `__exit__(*_)`
- **Signature:** `__enter__()`, `__exit__(*_)`
- **Parameters:** `__exit__` takes ignored varargs.
- **Returns:** `__enter__` returns `self` (context-manager support); `__exit__` calls `stop()` and returns `None`.

### `ApiClient`
- **Signature:** `ApiClient(configuration=None, header_name=None, header_value=None, cookie=None, pool_threads=1)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `configuration` | `Configuration` / None | `None` | Configuration; a fresh `Configuration()` is created when omitted. |
| `header_name` | str / None | `None` | Ignored (not stored). |
| `header_value` | str / None | `None` | Ignored (not stored). |
| `cookie` | str / None | `None` | Ignored (not stored). |
| `pool_threads` | int | `1` | Ignored (not stored). |

#### `call_api(resource_path, method, *args, **kwargs)`
- **Signature:** `call_api(resource_path, method, *args, **kwargs)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `resource_path` | str | — | API path (unused). |
| `method` | str | — | HTTP method (unused). |
| `*args, **kwargs` | — | — | Unused. |

- **Returns:** nothing.
- **Errors:** always raises `ApiException(503, 'Network unavailable on bare-metal NexusAI OS', body='Cannot connect to Kubernetes API server.')`. **STUB.**

#### `close()`
- **Signature:** `close()`
- **Parameters:** none.
- **Returns:** `None`. No-op.

#### `__enter__()` / `__exit__(*_)`
- **Signature:** `__enter__()`, `__exit__(*_)`
- **Returns:** `__enter__` returns `self`; `__exit__` calls `close()`.

### `CoreV1Api`
- **Signature:** `CoreV1Api(api_client=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `api_client` | `ApiClient` / None | `None` | API client; a fresh `ApiClient()` is created when omitted. |

Every method below is a **STUB**: it ignores all arguments and always raises `ApiException(503, 'Network unavailable on bare-metal NexusAI OS', body='Cannot connect to Kubernetes API server for operation: <op>')`.

#### `list_namespaced_pod(namespace='default', **kw)`
- **Signature:** `list_namespaced_pod(namespace='default', **kw)`
- **Parameters:** `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never returns — raises.
- **Errors:** `ApiException(503)` always. **STUB.**

#### `read_namespaced_pod(name, namespace='default', **kw)`
- **Signature:** `read_namespaced_pod(name, namespace='default', **kw)`
- **Parameters:** `name` (str, required); `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `create_namespaced_pod(namespace, body, **kw)`
- **Signature:** `create_namespaced_pod(namespace, body, **kw)`
- **Parameters:** `namespace` (str, required); `body` (dict/`V1Pod`, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `delete_namespaced_pod(name, namespace='default', **kw)`
- **Signature:** `delete_namespaced_pod(name, namespace='default', **kw)`
- **Parameters:** `name` (str, required); `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `list_namespaced_service(namespace='default', **kw)`
- **Signature:** `list_namespaced_service(namespace='default', **kw)`
- **Parameters:** `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `create_namespaced_service(namespace, body, **kw)`
- **Signature:** `create_namespaced_service(namespace, body, **kw)`
- **Parameters:** `namespace` (str, required); `body` (dict/`V1Service`, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `delete_namespaced_service(name, namespace='default', **kw)`
- **Signature:** `delete_namespaced_service(name, namespace='default', **kw)`
- **Parameters:** `name` (str, required); `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `list_namespaced_config_map(namespace='default', **kw)`
- **Signature:** `list_namespaced_config_map(namespace='default', **kw)`
- **Parameters:** `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `create_namespaced_config_map(namespace, body, **kw)`
- **Signature:** `create_namespaced_config_map(namespace, body, **kw)`
- **Parameters:** `namespace` (str, required); `body` (dict/`V1ConfigMap`, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `read_namespaced_config_map(name, namespace='default', **kw)`
- **Signature:** `read_namespaced_config_map(name, namespace='default', **kw)`
- **Parameters:** `name` (str, required); `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `replace_namespaced_config_map(name, namespace, body, **kw)`
- **Signature:** `replace_namespaced_config_map(name, namespace, body, **kw)`
- **Parameters:** `name` (str, required); `namespace` (str, required); `body` (dict, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `delete_namespaced_config_map(name, namespace='default', **kw)`
- **Signature:** `delete_namespaced_config_map(name, namespace='default', **kw)`
- **Parameters:** `name` (str, required); `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `list_namespaced_secret(namespace='default', **kw)`
- **Signature:** `list_namespaced_secret(namespace='default', **kw)`
- **Parameters:** `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `create_namespaced_secret(namespace, body, **kw)`
- **Signature:** `create_namespaced_secret(namespace, body, **kw)`
- **Parameters:** `namespace` (str, required); `body` (dict/`V1Secret`, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `list_namespace(**kw)`
- **Signature:** `list_namespace(**kw)`
- **Parameters:** `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `read_namespace(name, **kw)`
- **Signature:** `read_namespace(name, **kw)`
- **Parameters:** `name` (str, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `create_namespace(body, **kw)`
- **Signature:** `create_namespace(body, **kw)`
- **Parameters:** `body` (dict/`V1Namespace`, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `list_node(**kw)`
- **Signature:** `list_node(**kw)`
- **Parameters:** `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `read_node(name, **kw)`
- **Signature:** `read_node(name, **kw)`
- **Parameters:** `name` (str, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `list_namespaced_persistent_volume_claim(namespace='default', **kw)`
- **Signature:** `list_namespaced_persistent_volume_claim(namespace='default', **kw)`
- **Parameters:** `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `read_namespaced_pod_log(name, namespace='default', **kw)`
- **Signature:** `read_namespaced_pod_log(name, namespace='default', **kw)`
- **Parameters:** `name` (str, required); `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

### `AppsV1Api`
- **Signature:** `AppsV1Api(api_client=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `api_client` | `ApiClient` / None | `None` | API client; fresh `ApiClient()` when omitted. |

All methods below are **STUBs**: each ignores its arguments and raises `ApiException(503, ...)` with the operation name in the body.

#### `list_namespaced_deployment(namespace='default', **kw)`
- **Signature:** `list_namespaced_deployment(namespace='default', **kw)`
- **Parameters:** `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `read_namespaced_deployment(name, namespace='default', **kw)`
- **Signature:** `read_namespaced_deployment(name, namespace='default', **kw)`
- **Parameters:** `name` (str, required); `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `create_namespaced_deployment(namespace, body, **kw)`
- **Signature:** `create_namespaced_deployment(namespace, body, **kw)`
- **Parameters:** `namespace` (str, required); `body` (dict/`V1Deployment`, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `replace_namespaced_deployment(name, namespace, body, **kw)`
- **Signature:** `replace_namespaced_deployment(name, namespace, body, **kw)`
- **Parameters:** `name` (str, required); `namespace` (str, required); `body` (dict, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `patch_namespaced_deployment(name, namespace, body, **kw)`
- **Signature:** `patch_namespaced_deployment(name, namespace, body, **kw)`
- **Parameters:** `name` (str, required); `namespace` (str, required); `body` (dict, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `delete_namespaced_deployment(name, namespace='default', **kw)`
- **Signature:** `delete_namespaced_deployment(name, namespace='default', **kw)`
- **Parameters:** `name` (str, required); `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `list_namespaced_stateful_set(namespace='default', **kw)`
- **Signature:** `list_namespaced_stateful_set(namespace='default', **kw)`
- **Parameters:** `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `list_namespaced_daemon_set(namespace='default', **kw)`
- **Signature:** `list_namespaced_daemon_set(namespace='default', **kw)`
- **Parameters:** `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `list_namespaced_replica_set(namespace='default', **kw)`
- **Signature:** `list_namespaced_replica_set(namespace='default', **kw)`
- **Parameters:** `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

### `BatchV1Api`
- **Signature:** `BatchV1Api(api_client=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `api_client` | `ApiClient` / None | `None` | API client; fresh `ApiClient()` when omitted. |

All methods below are **STUBs** raising `ApiException(503)`.

#### `list_namespaced_job(namespace='default', **kw)`
- **Signature:** `list_namespaced_job(namespace='default', **kw)`
- **Parameters:** `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `create_namespaced_job(namespace, body, **kw)`
- **Signature:** `create_namespaced_job(namespace, body, **kw)`
- **Parameters:** `namespace` (str, required); `body` (dict/`V1Job`, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `delete_namespaced_job(name, namespace='default', **kw)`
- **Signature:** `delete_namespaced_job(name, namespace='default', **kw)`
- **Parameters:** `name` (str, required); `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `list_namespaced_cron_job(namespace='default', **kw)`
- **Signature:** `list_namespaced_cron_job(namespace='default', **kw)`
- **Parameters:** `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

### `NetworkingV1Api`
- **Signature:** `NetworkingV1Api(api_client=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `api_client` | `ApiClient` / None | `None` | API client; fresh `ApiClient()` when omitted. |

All methods below are **STUBs** raising `ApiException(503)`.

#### `list_namespaced_ingress(namespace='default', **kw)`
- **Signature:** `list_namespaced_ingress(namespace='default', **kw)`
- **Parameters:** `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `create_namespaced_ingress(namespace, body, **kw)`
- **Signature:** `create_namespaced_ingress(namespace, body, **kw)`
- **Parameters:** `namespace` (str, required); `body` (dict/`V1Ingress`, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

### `RbacAuthorizationV1Api`
- **Signature:** `RbacAuthorizationV1Api(api_client=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `api_client` | `ApiClient` / None | `None` | API client; fresh `ApiClient()` when omitted. |

All methods below are **STUBs** raising `ApiException(503)`.

#### `list_namespaced_role(namespace='default', **kw)`
- **Signature:** `list_namespaced_role(namespace='default', **kw)`
- **Parameters:** `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `create_namespaced_role(namespace, body, **kw)`
- **Signature:** `create_namespaced_role(namespace, body, **kw)`
- **Parameters:** `namespace` (str, required); `body` (dict/`V1Role`, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `list_namespaced_role_binding(namespace='default', **kw)`
- **Signature:** `list_namespaced_role_binding(namespace='default', **kw)`
- **Parameters:** `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `create_namespaced_role_binding(namespace, body, **kw)`
- **Signature:** `create_namespaced_role_binding(namespace, body, **kw)`
- **Parameters:** `namespace` (str, required); `body` (dict/`V1RoleBinding`, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `list_cluster_role(**kw)`
- **Signature:** `list_cluster_role(**kw)`
- **Parameters:** `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `list_cluster_role_binding(**kw)`
- **Signature:** `list_cluster_role_binding(**kw)`
- **Parameters:** `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

### `AutoscalingV2Api`
- **Signature:** `AutoscalingV2Api(api_client=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `api_client` | `ApiClient` / None | `None` | API client; fresh `ApiClient()` when omitted. |

All methods below are **STUBs** raising `ApiException(503)`.

#### `list_namespaced_horizontal_pod_autoscaler(namespace='default', **kw)`
- **Signature:** `list_namespaced_horizontal_pod_autoscaler(namespace='default', **kw)`
- **Parameters:** `namespace` (str, `'default'`); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `create_namespaced_horizontal_pod_autoscaler(namespace, body, **kw)`
- **Signature:** `create_namespaced_horizontal_pod_autoscaler(namespace, body, **kw)`
- **Parameters:** `namespace` (str, required); `body` (dict/`V1HorizontalPodAutoscaler`, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

### `StorageV1Api`
- **Signature:** `StorageV1Api(api_client=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `api_client` | `ApiClient` / None | `None` | API client; fresh `ApiClient()` when omitted. |

All methods below are **STUBs** raising `ApiException(503)`.

#### `list_storage_class(**kw)`
- **Signature:** `list_storage_class(**kw)`
- **Parameters:** `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `list_persistent_volume(**kw)`
- **Signature:** `list_persistent_volume(**kw)`
- **Parameters:** `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

### `CustomObjectsApi`
- **Signature:** `CustomObjectsApi(api_client=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `api_client` | `ApiClient` / None | `None` | API client; fresh `ApiClient()` when omitted. |

All methods below are **STUBs** raising `ApiException(503)`.

#### `list_cluster_custom_object(group, version, plural, **kw)`
- **Signature:** `list_cluster_custom_object(group, version, plural, **kw)`
- **Parameters:** `group` (str, required — CRD group); `version` (str, required); `plural` (str, required — resource plural); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `get_cluster_custom_object(group, version, plural, name, **kw)`
- **Signature:** `get_cluster_custom_object(group, version, plural, name, **kw)`
- **Parameters:** `group`, `version`, `plural` (str, required); `name` (str, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `create_cluster_custom_object(group, version, plural, body, **kw)`
- **Signature:** `create_cluster_custom_object(group, version, plural, body, **kw)`
- **Parameters:** `group`, `version`, `plural` (str, required); `body` (dict, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `list_namespaced_custom_object(group, version, namespace, plural, **kw)`
- **Signature:** `list_namespaced_custom_object(group, version, namespace, plural, **kw)`
- **Parameters:** `group`, `version`, `namespace`, `plural` (str, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `get_namespaced_custom_object(group, version, namespace, plural, name, **kw)`
- **Signature:** `get_namespaced_custom_object(group, version, namespace, plural, name, **kw)`
- **Parameters:** `group`, `version`, `namespace`, `plural`, `name` (str, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `create_namespaced_custom_object(group, version, namespace, plural, body, **kw)`
- **Signature:** `create_namespaced_custom_object(group, version, namespace, plural, body, **kw)`
- **Parameters:** `group`, `version`, `namespace`, `plural` (str, required); `body` (dict, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `replace_namespaced_custom_object(group, version, namespace, plural, name, body, **kw)`
- **Signature:** `replace_namespaced_custom_object(group, version, namespace, plural, name, body, **kw)`
- **Parameters:** `group`, `version`, `namespace`, `plural`, `name` (str, required); `body` (dict, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

#### `delete_namespaced_custom_object(group, version, namespace, plural, name, **kw)`
- **Signature:** `delete_namespaced_custom_object(group, version, namespace, plural, name, **kw)`
- **Parameters:** `group`, `version`, `namespace`, `plural`, `name` (str, required); `**kw` ignored.
- **Returns:** never — raises `ApiException(503)`. **STUB.**

### `client`
- **Signature:** `client` — class used purely as a namespace; no constructor call expected.
- **Parameters:** n/a.
- **Members:** re-exports, identical to the module-level objects: `ApiClient`, `Configuration`, `CoreV1Api`, `AppsV1Api`, `BatchV1Api`, `NetworkingV1Api`, `RbacAuthorizationV1Api`, `AutoscalingV2Api`, `StorageV1Api`, `CustomObjectsApi`, `Watch`, all model classes (`V1ObjectMeta`, `V1Pod`, `V1PodList`, `V1Service`, `V1ServiceList`, `V1Deployment`, `V1DeploymentList`, `V1ConfigMap`, `V1Secret`, `V1Namespace`, `V1Node`, `V1PersistentVolumeClaim`, `V1StatefulSet`, `V1DaemonSet`, `V1Job`, `V1CronJob`, `V1Ingress`, `V1ServiceAccount`, `V1Role`, `V1RoleBinding`, `V1ClusterRole`, `V1ClusterRoleBinding`, `V1HorizontalPodAutoscaler`, `V1ResourceRequirements`, `V1Container`, `V1EnvVar`, `V1ContainerPort`), and exceptions `ApiException`, `ConfigException`.
- **Note:** mirrors CPython `kubernetes.client`; `OpenApiException` is not re-exported here, and the `config` loader lives at module level only.

## The `config` object (module-level `_Config` instance)

`kubernetes.config` is a singleton `_Config` whose `_current` attribute holds a `Configuration` instance. All load methods are **STUBs** that raise `NotImplementedError` (no file or network I/O on bare-metal NexusAI OS).

### `load_incluster_config()`
- **Signature:** `load_incluster_config()`
- **Parameters:** none.
- **Returns:** nothing — always raises `NotImplementedError` ("In-cluster config requires network access unavailable on bare-metal NexusAI OS."). **STUB.**

### `load_kube_config(config_file=None, context=None, client_configuration=None, persist_config=True)`
- **Signature:** `load_kube_config(config_file=None, context=None, client_configuration=None, persist_config=True)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `config_file` | str / None | `None` | Kubeconfig path (unused). |
| `context` | str / None | `None` | Context name (unused). |
| `client_configuration` | `Configuration` / None | `None` | Target config object (unused). |
| `persist_config` | bool | `True` | Persistence flag (unused). |

- **Returns:** nothing — always raises `NotImplementedError` ("kubeconfig file I/O unavailable on bare-metal NexusAI OS."). **STUB.**

### `load_kube_config_from_dict(config_dict, context=None, client_configuration=None, persist_config=True)`
- **Signature:** `load_kube_config_from_dict(config_dict, context=None, client_configuration=None, persist_config=True)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `config_dict` | dict | — | Kubeconfig as a dict (unused). |
| `context` | str / None | `None` | Context name (unused). |
| `client_configuration` | `Configuration` / None | `None` | Target config object (unused). |
| `persist_config` | bool | `True` | Persistence flag (unused). |

- **Returns:** nothing — always raises `NotImplementedError` ("kubeconfig loading unavailable on bare-metal NexusAI OS."). **STUB.**

### `new_client_from_config(config_file=None, context=None)`
- **Signature:** `new_client_from_config(config_file=None, context=None)`
- **Parameters:** `config_file` (str / None, `None`); `context` (str / None, `None`) — both unused.
- **Returns:** nothing — always raises `NotImplementedError` ("kubeconfig client unavailable on bare-metal NexusAI OS."). **STUB.**

### `list_kube_config_contexts(config_file=None)`
- **Signature:** `list_kube_config_contexts(config_file=None)`
- **Parameters:** `config_file` (str / None, `None`) — unused.
- **Returns:** nothing — always raises `NotImplementedError` ("kubeconfig file I/O unavailable on bare-metal NexusAI OS."). **STUB.**

## Functions

### `build_deployment_manifest(name, namespace, image, replicas=1, labels=None, env_vars=None, cpu_request='100m', memory_request='128Mi', cpu_limit='500m', memory_limit='512Mi')`
- **Signature:** `build_deployment_manifest(name, namespace, image, replicas=1, labels=None, env_vars=None, cpu_request='100m', memory_request='128Mi', cpu_limit='500m', memory_limit='512Mi')`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `name` | str | — | Deployment/pod/container name. |
| `namespace` | str | — | Target namespace. |
| `image` | str | — | Container image reference. |
| `replicas` | int | `1` | Replica count. |
| `labels` | dict / None | `{'app': name}` | Selector/pod labels. |
| `env_vars` | dict / None | `{}` | Env name→value pairs; become `V1EnvVar`s. |
| `cpu_request` | str | `'100m'` | CPU request (Kubernetes quantity string). |
| `memory_request` | str | `'128Mi'` | Memory request. |
| `cpu_limit` | str | `'500m'` | CPU limit. |
| `memory_limit` | str | `'512Mi'` | Memory limit. |

- **Returns:** `dict` — a ready-to-apply `apps/v1` Deployment manifest with `metadata`, `spec.replicas`, `spec.selector.matchLabels`, and a single-container pod template (`env` and `resources` filled in).
- **Errors:** none. Pure-Python; no cluster connectivity required (per docstring).

### `build_service_manifest(name, namespace, port, target_port=None, service_type='ClusterIP', labels=None)`
- **Signature:** `build_service_manifest(name, namespace, port, target_port=None, service_type='ClusterIP', labels=None)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `name` | str | — | Service name. |
| `namespace` | str | — | Target namespace. |
| `port` | int | — | Exposed service port. |
| `target_port` | int / None | `None` | Backend target port; falls back to `port`. |
| `service_type` | str | `'ClusterIP'` | Service type (`ClusterIP` / `NodePort` / `LoadBalancer`). |
| `labels` | dict / None | `{'app': name}` | Selector labels. |

- **Returns:** `dict` — a `v1` Service manifest with `metadata`, `spec.selector`, `spec.type`, and one entry in `spec.ports` (`port` / `targetPort`).
- **Errors:** none. Pure-Python; no cluster connectivity required (per docstring).

## Example

```python
import kubernetes
from kubernetes import client

# Offline manifest construction (works on bare-metal NexusAI OS).
deploy = kubernetes.build_deployment_manifest(
    name='web', namespace='default', image='nginx:1.25',
    replicas=2, env_vars={'MODE': 'edge'},
)
svc = kubernetes.build_service_manifest('web', 'default', port=80)

# Object model usage.
meta = client.V1ObjectMeta(name='web', labels={'app': 'web'})
pod = client.V1Pod(metadata=meta, spec={'containers': []})
print(pod.to_dict())          # {'apiVersion': 'v1', 'kind': 'Pod', 'metadata': {...}}
print(pod)                    # V1Pod(name="web")

# Network calls are stubs: this raises ApiException(status=503).
v1 = client.CoreV1Api()
try:
    v1.list_namespaced_pod('default')
except client.ApiException as e:
    print('stubbed:', e.status)   # 503

# Kubeconfig loading is also stubbed (raises NotImplementedError).
# kubernetes.config.load_kube_config()
```
