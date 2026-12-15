import struct

# Create 10 frames of raw RGB video (320x240)
# Format: R, G, B, R, G, B...
width, height = 320, 240
frames = []

for i in range(10):
    frame_data = bytearray()
    # Simple moving square animation
    sq_size = 40
    sq_x = (i * 30) % (width - sq_size)
    sq_y = (height - sq_size) // 2

    for y in range(height):
        for x in range(width):
            # Background gradient
            r = int((x / width) * 255)
            g = int((y / height) * 255)
            b = 100

            # Draw moving square
            if sq_x <= x < sq_x + sq_size and sq_y <= y < sq_y + sq_size:
                r, g, b = 255, 255, 0 # Yellow square

            frame_data.extend((r, g, b))

    frames.append(frame_data)

# Write to file
with open('assets/video_raw.bin', 'wb') as f:
    for frame in frames:
        f.write(frame)

print(f"Generated assets/video_raw.bin ({len(frames)} frames, {width}x{height})")
