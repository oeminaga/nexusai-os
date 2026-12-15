#! Medical Image Processing Module — High-level Python API
#
# Provides image processing functions built to support HIPAA safeguards,
# with automatic audit logging and encryption support.

import _medimg
import _audit

class MedicalImage:
    """Represents a medical image with optional encryption."""

    def __init__(self, width=512, height=512, user_id=0):
        """Create a new blank medical image."""
        self.handle = _medimg.create(width, height)
        self.user_id = user_id
        self.width = width
        self.height = height
        if self.handle < 0:
            raise OSError("Failed to create image")

    def grayscale(self):
        """Convert image to grayscale (identity for already-grayscale)."""
        result = _medimg.grayscale(self.handle, self.user_id)
        if result < 0:
            raise OSError("Grayscale conversion failed")
        return self

    def blur(self):
        """Apply Gaussian blur (3x3 kernel)."""
        result = _medimg.blur(self.handle, self.user_id)
        if result < 0:
            raise OSError("Blur filter failed")
        return self

    def sobel_edges(self):
        """Apply Sobel edge detection."""
        result = _medimg.sobel_edges(self.handle, self.user_id)
        if result < 0:
            raise OSError("Sobel edge detection failed")
        return self

    def encrypt(self):
        """Encrypt image at rest using master key."""
        encrypted_bytes = _medimg.encrypt(self.handle, self.user_id)
        if encrypted_bytes is None:
            raise OSError("Encryption failed")
        return encrypted_bytes

    @staticmethod
    def decrypt(encrypted_bytes, user_id=0):
        """Decrypt image from encrypted bytes."""
        handle = _medimg.decrypt(encrypted_bytes, user_id)
        if handle < 0:
            raise OSError("Decryption failed")
        new_image = MedicalImage.__new__(MedicalImage)
        new_image.handle = handle
        new_image.user_id = user_id
        new_image.width, new_image.height = _medimg.dims(handle)
        return new_image

    def hash(self):
        """Get HMAC-SHA256 hash of image for integrity verification."""
        hash_bytes = _medimg.hash(self.handle, self.user_id)
        if hash_bytes is None:
            raise OSError("Hash computation failed")
        return hash_bytes

    def dims(self):
        """Get image dimensions (width, height)."""
        return _medimg.dims(self.handle)

    @staticmethod
    def from_dicom(dicom_bytes, user_id=0):
        """Parse DICOM file and return MedicalImage."""
        handle = _medimg.dicom_parse(dicom_bytes, user_id)
        if handle < 0:
            raise OSError("DICOM parsing failed")
        new_image = MedicalImage.__new__(MedicalImage)
        new_image.handle = handle
        new_image.user_id = user_id
        new_image.width, new_image.height = _medimg.dims(handle)
        return new_image


# Module-level functions for direct access

def create_image(width, height, user_id=0):
    """Create a blank medical image."""
    return MedicalImage(width, height, user_id)

def load_dicom(dicom_bytes, user_id=0):
    """Load DICOM file as MedicalImage."""
    return MedicalImage.from_dicom(dicom_bytes, user_id)

def encrypt_image(image, user_id=0):
    """Encrypt a medical image."""
    if isinstance(image, MedicalImage):
        return image.encrypt()
    raise TypeError("Expected MedicalImage")

def decrypt_image(encrypted_bytes, user_id=0):
    """Decrypt a medical image."""
    return MedicalImage.decrypt(encrypted_bytes, user_id)

def hash_image(image, user_id=0):
    """Get hash of a medical image."""
    if isinstance(image, MedicalImage):
        return image.hash()
    raise TypeError("Expected MedicalImage")
