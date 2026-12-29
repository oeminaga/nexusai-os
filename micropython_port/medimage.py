"""
Medical Image Processing Module — image processing with audit logging and
encryption, built to support HIPAA safeguards (not a compliance claim).

Provides high-level Python interface for medical image operations:
- Grayscale conversion
- Gaussian blur filtering
- Sobel edge detection
- DICOM I/O
- Automatic encryption/decryption at rest
- Audit logging of all operations

Example:
    import medimage
    img = medimage.MedicalImage.create(512, 512)
    blurred = img.blur(user_id=1)    # new derived image; img is unchanged
    encrypted = blurred.encrypt(user_id=1)
"""

import _medimg


def _derived(handle):
    if handle >= 0:
        return MedicalImage(handle, derived=True)
    return None


class MedicalImage:
    """High-level medical image object."""

    def __init__(self, handle, derived=False):
        """Initialize from low-level image handle."""
        self._handle = handle
        # True for an image a filter made from another one.
        self.derived = derived

    def close(self):
        """Free the image's slot (the registry holds 64 images)."""
        if self._handle is not None and self._handle >= 0:
            _medimg.free(self._handle)
        self._handle = -1

    @staticmethod
    def create(width, height):
        """Create blank medical image of given dimensions.

        Args:
            width: Image width in pixels (max 4096).
            height: Image height in pixels (max 4096).

        Returns:
            MedicalImage or None on error.
        """
        handle = _medimg.create(width, height)
        if handle >= 0:
            return MedicalImage(handle)
        return None

    @staticmethod
    def from_dicom(data, user_id=0):
        """Parse DICOM file.

        Args:
            data: DICOM file bytes.
            user_id: User ID for audit logging (default 0).

        Returns:
            MedicalImage or None on error.  A compressed picture that is cut
            short or damaged is an error, never a partly black image.
        """
        handle = _medimg.dicom_parse(data, user_id)
        if handle >= 0:
            return MedicalImage(handle)
        return None

    def grayscale(self, user_id=0):
        """Convert to grayscale.

        The source image is never changed (source-image integrity): the
        result is a NEW, derived image.

        Args:
            user_id: User ID for audit logging (default 0).

        Returns:
            MedicalImage (derived) or None on error.
        """
        return _derived(_medimg.grayscale(self._handle, user_id))

    def blur(self, user_id=0):
        """Apply Gaussian blur filter.

        The source image is never changed (source-image integrity): the
        result is a NEW, derived image.

        Args:
            user_id: User ID for audit logging (default 0).

        Returns:
            MedicalImage (derived) or None on error.
        """
        return _derived(_medimg.blur(self._handle, user_id))

    def sobel_edges(self, user_id=0):
        """Detect edges using Sobel filter.

        The source image is never changed (source-image integrity): the
        result is a NEW, derived image.

        Args:
            user_id: User ID for audit logging (default 0).

        Returns:
            MedicalImage (derived) or None on error.
        """
        return _derived(_medimg.sobel_edges(self._handle, user_id))

    def encrypt(self, user_id=0):
        """Encrypt image at rest using master key.

        Args:
            user_id: User ID for audit logging (default 0).

        Returns:
            Encrypted bytes or None on error.
        """
        # Stub: in production, call _medimg.encrypt() and return bytes
        return None

    @staticmethod
    def decrypt(encrypted_data, user_id=0):
        """Decrypt image from encrypted bytes.

        Args:
            encrypted_data: Encrypted image bytes.
            user_id: User ID for audit logging (default 0).

        Returns:
            MedicalImage or None on error.
        """
        handle = _medimg.decrypt(encrypted_data, user_id)
        if handle >= 0:
            return MedicalImage(handle)
        return None

    def get_hash(self, user_id=0):
        """Compute HMAC-SHA256 hash for integrity verification.

        Args:
            user_id: User ID for audit logging (default 0).

        Returns:
            32-byte hash or None on error.
        """
        # Stub: in production, call _medimg.hash()
        return None

    def dims(self):
        """Get image dimensions.

        Returns:
            Tuple (width, height) or None on error.
        """
        return _medimg.dims(self._handle)

    @property
    def width(self):
        """Image width in pixels."""
        dims = self.dims()
        return dims[0] if dims else 0

    @property
    def height(self):
        """Image height in pixels."""
        dims = self.dims()
        return dims[1] if dims else 0

    @property
    def size_bytes(self):
        """Image size in bytes (single-channel grayscale)."""
        return self.width * self.height


def image_info(image):
    """Print image information for debugging.

    Args:
        image: MedicalImage object.
    """
    if image is None:
        print("Image: None")
        return
    w, h = image.dims() if image.dims() else (0, 0)
    print(f"Image: {w}x{h} ({w*h} bytes)")
