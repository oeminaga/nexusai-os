#! Secure Webhooks Module — High-level Python API
#
# Provides webhook delivery built to support HIPAA transmission safeguards: TLS 1.3,
# payload encryption, and HMAC signing.

import _webhook
import _audit

class WebhookEndpoint:
    """Represents a secure webhook endpoint."""

    def __init__(self, endpoint_id, url):
        """Register a webhook endpoint."""
        if not url.startswith("https://"):
            raise ValueError("Webhooks require HTTPS (TLS 1.3)")

        self.endpoint_id = endpoint_id
        self.url = url

        # Register with kernel
        url_bytes = url.encode('utf-8') if isinstance(url, str) else url
        result = _webhook.register(endpoint_id, url_bytes)
        if result < 0:
            raise OSError(f"Failed to register webhook endpoint {endpoint_id}")

    def send(self, event_type, payload, user_id=0):
        """Send event to webhook endpoint."""
        event_type_bytes = event_type.encode('utf-8') if isinstance(event_type, str) else event_type
        payload_bytes = payload.encode('utf-8') if isinstance(payload, str) else payload

        result = _webhook.send(self.endpoint_id, event_type_bytes, payload_bytes, user_id)
        if result < 0:
            raise OSError(f"Failed to send webhook to endpoint {self.endpoint_id}")
        return result

    def unregister(self):
        """Unregister this webhook endpoint."""
        result = _webhook.unregister(self.endpoint_id)
        if result < 0:
            raise OSError(f"Failed to unregister webhook endpoint {self.endpoint_id}")

class WebhookManager:
    """Manages multiple webhook endpoints."""

    def __init__(self):
        self.endpoints = {}

    def add_endpoint(self, endpoint_id, url):
        """Add a new webhook endpoint."""
        ep = WebhookEndpoint(endpoint_id, url)
        self.endpoints[endpoint_id] = ep
        return ep

    def get_endpoint(self, endpoint_id):
        """Get webhook endpoint by ID."""
        return self.endpoints.get(endpoint_id)

    def remove_endpoint(self, endpoint_id):
        """Remove webhook endpoint."""
        if endpoint_id in self.endpoints:
            self.endpoints[endpoint_id].unregister()
            del self.endpoints[endpoint_id]

    def count(self):
        """Get count of registered endpoints."""
        return _webhook.count()

    def send_all(self, event_type, payload, user_id=0):
        """Send event to all registered endpoints."""
        results = {}
        for endpoint_id, ep in self.endpoints.items():
            try:
                results[endpoint_id] = ep.send(event_type, payload, user_id)
            except OSError as e:
                results[endpoint_id] = -1
        return results

# Module-level functions

def sign_webhook(payload, user_id=0):
    """Sign payload with HMAC-SHA256."""
    payload_bytes = payload.encode('utf-8') if isinstance(payload, str) else payload
    signature = _webhook.sign(payload_bytes, user_id)
    if signature is None:
        raise OSError("Webhook signing failed")
    return signature

def encrypt_webhook(payload, user_id=0):
    """Encrypt webhook payload (AES-256-GCM)."""
    payload_bytes = payload.encode('utf-8') if isinstance(payload, str) else payload
    encrypted = _webhook.encrypt(payload_bytes, user_id)
    if encrypted is None:
        raise OSError("Webhook encryption failed")
    return encrypted

def decrypt_webhook(encrypted_data, user_id=0):
    """Decrypt webhook payload."""
    encrypted_bytes = encrypted_data if isinstance(encrypted_data, bytes) else encrypted_data.encode('utf-8')
    payload = _webhook.decrypt(encrypted_bytes, user_id)
    if payload is None:
        raise OSError("Webhook decryption failed")
    return payload.decode('utf-8') if isinstance(payload, bytes) else payload

def register_endpoint(endpoint_id, url):
    """Register a webhook endpoint."""
    return WebhookEndpoint(endpoint_id, url)

def unregister_endpoint(endpoint_id):
    """Unregister a webhook endpoint."""
    result = _webhook.unregister(endpoint_id)
    if result < 0:
        raise OSError(f"Failed to unregister webhook endpoint {endpoint_id}")

def endpoint_count():
    """Get count of registered webhook endpoints."""
    return _webhook.count()
