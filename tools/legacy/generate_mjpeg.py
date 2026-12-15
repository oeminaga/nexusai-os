import struct

# Create a minimal valid JPEG image (1x1 solid color) is hard without a library.
# Instead, let's create uncompressed RGB frames but wrap them in a custom "M-RAW" format
# that mimics video structure, OR try to use PIL if available to save legitimate JPEGs.
# Given the user specifically asked for "MJPEG", I should try to make real JPEGs.

try:
    from PIL import Image, ImageDraw
    import io

    frames = []
    width, height = 320, 240

    # Create 30 frames of animation
    for i in range(30):
        img = Image.new('RGB', (width, height), color=(0, 0, 0))
        draw = ImageDraw.Draw(img)

        # Draw moving circle
        x = (i * 10) % width
        y = height // 2
        r = 30
        draw.ellipse([x-r, y-r, x+r, y+r], fill=(255, 100, 100))

        # Draw frame counter
        # (Text might fail without default font, so stick to shapes)
        draw.rectangle([10, 10, 10 + i * 5, 30], fill=(0, 255, 0))

        # Save as JPEG
        output = io.BytesIO()
        img.save(output, format='JPEG', quality=50)
        frames.append(output.getvalue())

    # Concatenate frames to make MJPEG
    with open('assets/video_test.mjpeg', 'wb') as f:
        for frame in frames:
            f.write(frame)
            # No specific delimiter needed for simple concatenation if parser looks for SOI/EOI
            # But standard MJPEG over HTTP uses boundaries.
            # We'll just concatenate directly like many IP cameras do.

    print(f"Generated assets/video_test.mjpeg with {len(frames)} frames.")

except ImportError:
    print("PIL not found. Cannot generate JPEGs.")
    # Fallback to creating a dummy file that the Rust code can detect and fail gracefully on
    with open('assets/video_test.mjpeg', 'wb') as f:
        f.write(b'NO_PIL_FALLBACK')
