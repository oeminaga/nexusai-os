"""Deep video rendering diagnostics — run with: python diag_video.py"""
import _gui
import _camera

def p(msg):
    print('[VDIAG] ' + msg)

def run():
    p('=== Video Rendering Pipeline Diagnostics ===')

    # 1. Screen info
    sw, sh = _gui.screen_size()
    p('1. screen_size = %dx%d' % (sw, sh))

    # 2. Display info
    try:
        di = _gui.display_info()
        p('2. display_info = ' + str(di))
    except Exception as e:
        p('2. display_info error: ' + str(e))

    # 3. Mouse test (checks event loop will work)
    mx, my, mb = _gui.mouse()
    p('3. mouse = (%d, %d, %d)' % (mx, my, mb))

    # 4. Begin/end frame test (checks virtio-gpu flush works)
    p('4. begin_frame...')
    _gui.begin_frame()
    p('4. begin_frame OK')

    # 4a. Fill screen red to prove we can render
    _gui.fill_rect(0, 0, sw, sh, 0xFFFF0000)
    p('4a. fill_rect red OK')

    _gui.end_frame()
    p('4. end_frame OK')

    # 5. MJPEG stream open
    p('5. opening demo mjpeg stream...')
    try:
        ok = _camera.mjpeg_demo_stream_open(320, 240, 4)
        p('5. mjpeg_demo_stream_open(320,240,4) = %s' % str(ok))
    except Exception as e:
        p('5. mjpeg_demo_stream_open error: ' + str(e))
        return

    # 6. Wait briefly for core 1 to decode a frame
    import time
    p('6. waiting 2s for JPEG decode on core 1...')
    time.sleep(2)

    # 7. Check stream status
    try:
        active = _camera.mjpeg_demo_stream_active()
        p('7. mjpeg_demo_stream_active = %s' % str(active))
    except Exception as e:
        p('7. active check: ' + str(e))

    # 8. Try blit
    p('8. testing demo_stream_blit...')
    _gui.begin_frame()
    try:
        blit_ok = _camera.demo_stream_blit(50, 50)
        p('8. demo_stream_blit(50,50) = %s' % str(blit_ok))
    except Exception as e:
        p('8. demo_stream_blit error: ' + str(e))
    _gui.end_frame()
    p('8. end_frame after blit OK')

    # 9. Try multiple blits
    p('9. testing 5 consecutive blits with 500ms gaps...')
    for i in range(5):
        time.sleep(0.5)
        _gui.begin_frame()
        try:
            ok = _camera.demo_stream_blit(50, 50)
            p('9.%d blit=%s' % (i, str(ok)))
        except Exception as e:
            p('9.%d error: %s' % (i, str(e)))
        _gui.end_frame()

    # 10. Direct draw_rgb test (bypasses mjpeg pipeline)
    p('10. testing direct draw_rgb...')
    # Create a small 8x8 RGB buffer - pure green
    w, h = 8, 8
    buf = bytearray(w * h * 3)
    for i in range(w * h):
        buf[i*3 + 0] = 0    # R
        buf[i*3 + 1] = 255  # G
        buf[i*3 + 2] = 0    # B
    _gui.begin_frame()
    _gui.draw_rgb(100, 100, w, h, buf)
    _gui.end_frame()
    p('10. draw_rgb 8x8 green block at (100,100) OK')

    # 11. Larger direct draw - 64x64 blue
    p('11. testing larger 64x64 draw_rgb...')
    w2, h2 = 64, 64
    buf2 = bytearray(w2 * h2 * 3)
    for i in range(w2 * h2):
        buf2[i*3 + 0] = 0
        buf2[i*3 + 1] = 0
        buf2[i*3 + 2] = 255
    _gui.begin_frame()
    _gui.draw_rgb(200, 200, w2, h2, buf2)
    _gui.end_frame()
    p('11. draw_rgb 64x64 blue block at (200,200) OK')

    # 12. Test cv2 VideoCapture directly
    p('12. testing cv2.VideoCapture(demo:mjpeg)...')
    try:
        import cv2
        cap = cv2.VideoCapture('demo:mjpeg', width=320, height=240, fps=4)
        p('12. VideoCapture created, isOpened=%s' % str(cap.isOpened()))
        p('12. uses_native_blit=%s' % str(cap.uses_native_blit()))
        time.sleep(1)  # let decoder produce a frame
        ret, frame = cap.read()
        p('12. read() => ret=%s frame_type=%s' % (str(ret), type(frame).__name__))
        if frame is not None:
            p('12. frame len=%d' % len(frame))
        else:
            p('12. frame is None')
    except Exception as e:
        p('12. cv2 error: ' + str(e))

    # 13. Close stream
    p('13. closing stream...')
    try:
        _camera.mjpeg_demo_stream_close()
        p('13. stream closed')
    except:
        pass

    # 14. Pause and show a colored screen so user can see something
    p('14. Drawing test pattern...')
    _gui.begin_frame()
    # Red bar
    _gui.fill_rect(0, 0, sw, sh//4, 0xFFFF0000)
    # Green bar
    _gui.fill_rect(0, sh//4, sw, sh//4, 0xFF00FF00)
    # Blue bar
    _gui.fill_rect(0, sh//2, sw, sh//4, 0xFF0000FF)
    # White bar
    _gui.fill_rect(0, 3*sh//4, sw, sh//4, 0xFFFFFFFF)
    # Label
    _gui.draw_text(10, 10, 'VDIAG test pattern', 0xFFFFFFFF, 0, 1)
    _gui.end_frame()
    p('14. test pattern drawn - check QEMU window!')

    p('=== Diagnostics Complete ===')

run()
