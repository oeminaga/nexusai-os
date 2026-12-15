# gl.py — NexusAI OS OpenGL ES 2.0 / 3.0 / 3.2 module
#
# Provides a full OpenGL ES 2.0-compatible Python API backed by the kernel's
# VirGL hardware-accelerated pipeline (virtio-gpu-gl).
#
# Two back-ends are available:
#   1) Legacy (nexusai_gl_*) — basic clear/draw_arrays/swap for colour-cube demo
#   2) Full GLES (nexusai_gles_*) — complete shader, buffer, texture, FBO API
#
# The full API is only available when the gles2.rs kernel module is linked.
#
# Usage:
#   import gl
#   gl.init()
#   vs = gl.create_shader(gl.VERTEX_SHADER)
#   gl.shader_source(vs, vert_src)
#   gl.compile_shader(vs)
#   fs = gl.create_shader(gl.FRAGMENT_SHADER)
#   gl.shader_source(fs, frag_src)
#   gl.compile_shader(fs)
#   prog = gl.create_program()
#   gl.attach_shader(prog, vs)
#   gl.attach_shader(prog, fs)
#   gl.link_program(prog)
#   gl.use_program(prog)
#   gl.clear_color(0.1, 0.1, 0.3, 1.0)
#   gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT)
#   gl.swap_buffers()
#   gl.shutdown()

import struct as _struct

# ── OpenGL ES constants ──────────────────────────────────────────────────

# Clear masks
COLOR_BUFFER_BIT   = 0x01
DEPTH_BUFFER_BIT   = 0x02
STENCIL_BUFFER_BIT = 0x04

# Primitive types
POINTS         = 0
LINES          = 1
LINE_STRIP     = 2
LINE_LOOP      = 3
TRIANGLES      = 4
TRIANGLE_STRIP = 5
TRIANGLE_FAN   = 6

# Boolean
TRUE  = 1
FALSE = 0

# Data types
BYTE           = 0x1400
UNSIGNED_BYTE  = 0x1401
SHORT          = 0x1402
UNSIGNED_SHORT = 0x1403
INT            = 0x1404
UNSIGNED_INT   = 0x1405
FLOAT          = 0x1406

# Enable / capability constants
TEXTURE_2D      = 0x0DE1
CULL_FACE       = 0x0B44
BLEND           = 0x0BE2
DEPTH_TEST      = 0x0B71
STENCIL_TEST    = 0x0B90
SCISSOR_TEST    = 0x0C11
POLYGON_OFFSET_FILL = 0x8037
SAMPLE_ALPHA_TO_COVERAGE = 0x809E
SAMPLE_COVERAGE = 0x80A0
DITHER          = 0x0BD0

# Blend factors
ZERO                     = 0
ONE                      = 1
SRC_COLOR                = 0x0300
ONE_MINUS_SRC_COLOR      = 0x0301
SRC_ALPHA                = 0x0302
ONE_MINUS_SRC_ALPHA      = 0x0303
DST_ALPHA                = 0x0304
ONE_MINUS_DST_ALPHA      = 0x0305
DST_COLOR                = 0x0306
ONE_MINUS_DST_COLOR      = 0x0307
SRC_ALPHA_SATURATE       = 0x0308

# Blend equations
FUNC_ADD              = 0x8006
FUNC_SUBTRACT         = 0x800A
FUNC_REVERSE_SUBTRACT = 0x800B
MIN                   = 0x8007
MAX                   = 0x8008

# Depth / stencil functions
NEVER    = 0x0200
LESS     = 0x0201
EQUAL    = 0x0202
LEQUAL   = 0x0203
GREATER  = 0x0204
NOTEQUAL = 0x0205
GEQUAL   = 0x0206
ALWAYS   = 0x0207

# Stencil ops
KEEP      = 0x1E00
REPLACE   = 0x1E01
INCR      = 0x1E02
DECR      = 0x1E03
INVERT    = 0x150A
INCR_WRAP = 0x8507
DECR_WRAP = 0x8508

# Face winding
CW  = 0x0900
CCW = 0x0901
FRONT = 0x0404
BACK  = 0x0405
FRONT_AND_BACK = 0x0408

# Texture targets / params
TEXTURE_MIN_FILTER = 0x2801
TEXTURE_MAG_FILTER = 0x2800
TEXTURE_WRAP_S     = 0x2802
TEXTURE_WRAP_T     = 0x2803
NEAREST            = 0x2600
LINEAR             = 0x2601
NEAREST_MIPMAP_NEAREST = 0x2700
LINEAR_MIPMAP_NEAREST  = 0x2701
NEAREST_MIPMAP_LINEAR  = 0x2702
LINEAR_MIPMAP_LINEAR   = 0x2703
REPEAT             = 0x2901
CLAMP_TO_EDGE      = 0x812F
MIRRORED_REPEAT    = 0x8370
TEXTURE0           = 0x84C0
TEXTURE1           = 0x84C1
TEXTURE2           = 0x84C2
TEXTURE3           = 0x84C3
TEXTURE4           = 0x84C4
TEXTURE5           = 0x84C5
TEXTURE6           = 0x84C6
TEXTURE7           = 0x84C7

# Texture internal formats / pixel formats
ALPHA              = 0x1906
LUMINANCE          = 0x1909
LUMINANCE_ALPHA    = 0x190A
RGB                = 0x1907
RGBA               = 0x1908
DEPTH_COMPONENT    = 0x1902
DEPTH_COMPONENT16  = 0x81A5
DEPTH_COMPONENT24  = 0x81A6
DEPTH_COMPONENT32F = 0x8CAC
DEPTH24_STENCIL8   = 0x88F0
R8                 = 0x8229
RG8                = 0x822B
RGB8               = 0x8051
RGBA8              = 0x8058
RGBA4              = 0x8056
RGB565             = 0x8D62
RGB5_A1            = 0x8057
SRGB8              = 0x8C41
SRGB8_ALPHA8       = 0x8C43

# Shader types
VERTEX_SHADER   = 0x8B31
FRAGMENT_SHADER = 0x8B30
COMPUTE_SHADER  = 0x91B9

# Shader / program query params
COMPILE_STATUS  = 0x8B81
LINK_STATUS     = 0x8B82
DELETE_STATUS    = 0x8B80
SHADER_TYPE     = 0x8B4F
INFO_LOG_LENGTH = 0x8B84
ACTIVE_UNIFORMS = 0x8B86
ACTIVE_ATTRIBUTES = 0x8B89

# Buffer targets
ARRAY_BUFFER         = 0x8892
ELEMENT_ARRAY_BUFFER = 0x8893
UNIFORM_BUFFER       = 0x8A11

# Buffer usage hints
STATIC_DRAW  = 0x88E4
DYNAMIC_DRAW = 0x88E8
STREAM_DRAW  = 0x88E0

# Framebuffer / Renderbuffer
FRAMEBUFFER  = 0x8D40
READ_FRAMEBUFFER = 0x8CA8
DRAW_FRAMEBUFFER = 0x8CA9
RENDERBUFFER     = 0x8D41
COLOR_ATTACHMENT0 = 0x8CE0
DEPTH_ATTACHMENT  = 0x8D00
STENCIL_ATTACHMENT = 0x8D20
DEPTH_STENCIL_ATTACHMENT = 0x821A
FRAMEBUFFER_COMPLETE = 0x8CD5

# Error codes
NO_ERROR          = 0
INVALID_ENUM      = 0x0500
INVALID_VALUE     = 0x0501
INVALID_OPERATION = 0x0502
OUT_OF_MEMORY     = 0x0505

# Pixel store
PACK_ALIGNMENT   = 0x0D05
UNPACK_ALIGNMENT = 0x0CF5

# Compute shaders / shader storage buffers (ES 3.1+)
COMPUTE_SHADER        = 0x91B9
SHADER_STORAGE_BUFFER = 0x90D2
SHADER_STORAGE_BARRIER_BIT = 0x00002000
BUFFER_UPDATE_BARRIER_BIT  = 0x00000200
ALL_BARRIER_BITS           = 0xFFFFFFFF

# String queries
VERSION  = 'VERSION'
RENDERER = 'RENDERER'
VENDOR   = 'VENDOR'

GL_VERSION  = 'OpenGL ES 2.0 (NexusAI VirGL)'
GL_RENDERER = 'NexusAI VirGL'
GL_VENDOR   = 'NexusAI'

# ── Native bindings ──────────────────────────────────────────────────────

try:
    import _camera as _cam
    _HAS_NATIVE = hasattr(_cam, 'sw_render_cube')
    _HAS_GPU_3D = hasattr(_cam, 'gpu_3d_status')
    _HAS_GL     = hasattr(_cam, 'gl_init')
    _HAS_GLES   = hasattr(_cam, 'gles_init')
except ImportError:
    _cam = None
    _HAS_NATIVE = False
    _HAS_GPU_3D = False
    _HAS_GL     = False
    _HAS_GLES   = False


def _hardware_status():
    if not _HAS_GPU_3D:
        return {
            'ready': False,
            'feature': 'unavailable',
            'guest_submit': False,
        }
    try:
        feature, _capsets, guest_submit, _virgl_capset, _virgl_version, _virgl_size = _cam.gpu_3d_status()
        return {
            'ready': bool(feature != 'unavailable' and guest_submit),
            'feature': feature,
            'guest_submit': bool(guest_submit),
        }
    except Exception:
        return {
            'ready': False,
            'feature': 'unavailable',
            'guest_submit': False,
        }


# ── Vertex data helper ──────────────────────────────────────────────────

def array(fmt, data):
    """Pack a list of numbers into a bytes buffer suitable for draw_arrays.

    Parameters
    ----------
    fmt  : str — 'f' for 32-bit float (the only supported format)
    data : list/tuple of numbers

    Returns
    -------
    bytes — packed binary buffer
    """
    if fmt != 'f':
        raise ValueError("only 'f' (float32) format supported")
    return _struct.pack('<%df' % len(data), *data)


# ── Context lifecycle ────────────────────────────────────────────────────

def init():
    """Initialise the hardware GL context at the current display resolution.

    Raises OSError if VirGL is not available.
    """
    if not _HAS_GL:
        raise OSError('GL native bindings not available')
    _cam.gl_init()


def shutdown():
    """Release the GL context and free GPU resources."""
    if _HAS_GL:
        _cam.gl_shutdown()


def is_active():
    """Return True if the GL context is currently initialised."""
    if _HAS_GL:
        return bool(_cam.gl_is_active())
    return False


# ── Drawing commands ─────────────────────────────────────────────────────

def clear_color(r, g, b, a=1.0):
    """Set the colour used by clear()."""
    if _HAS_GL:
        _cam.gl_clear_color(float(r), float(g), float(b), float(a))


def clear(mask=COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT):
    """Clear the framebuffer.  *mask* is a bitmask of COLOR_BUFFER_BIT / DEPTH_BUFFER_BIT."""
    if _HAS_GL:
        _cam.gl_clear(int(mask))


def viewport(x, y, width, height):
    """Set the viewport rectangle."""
    if _HAS_GL:
        _cam.gl_viewport(int(x), int(y), int(width), int(height))


def draw_arrays(mode, vertex_data):
    """Draw primitives from packed vertex data.

    Parameters
    ----------
    mode        : int — one of POINTS, LINES, TRIANGLES, etc.
    vertex_data : bytes — packed f32 buffer (8 floats per vertex:
                  x, y, z, w, r, g, b, a)

    Returns
    -------
    int — number of vertices drawn
    """
    if not _HAS_GL:
        raise OSError('GL not available')
    return _cam.gl_draw_arrays(int(mode), vertex_data)


def swap_buffers():
    """Present the rendered frame to the display."""
    if _HAS_GL:
        _cam.gl_swap_buffers()


def get_size():
    """Return (width, height) of the current GL framebuffer."""
    if _HAS_GL:
        return _cam.gl_get_size()
    return (0, 0)


# ── Query / status ───────────────────────────────────────────────────────

def is_available():
    """Return True when the system supports hardware GL."""
    return _HAS_GL


def get_string(name):
    """Return an OpenGL-style string constant."""
    if name == VERSION:
        return GL_VERSION
    if name == RENDERER:
        return GL_RENDERER
    if name == VENDOR:
        return GL_VENDOR
    return ''


def get_status():
    """Return a dict describing the current GL capability."""
    hw = _hardware_status()
    return {
        'available': _HAS_GL,
        'active': is_active(),
        'mode': 'hardware' if hw['ready'] else 'software',
        'renderer': GL_RENDERER,
        'version': GL_VERSION,
        'hardware_ready': hw['ready'],
        'hardware_feature': hw['feature'],
        'hardware_probe_ok': hw['guest_submit'],
    }


def render_cube_demo(frames=30, fps=30):
    """Render a spinning colour-cube demo directly to the framebuffer.

    Parameters
    ----------
    frames : int — number of animation frames (1-600, default 30)
    fps    : int — target frame rate (1-60, default 30)

    Returns
    -------
    int — number of frames actually rendered
    """
    if _HAS_NATIVE:
        return int(_cam.sw_render_cube(int(frames), int(fps)))
    return 0


# ═══════════════════════════════════════════════════════════════════════
#  Full OpenGL ES 2.0 / 3.0 / 3.2 API (backed by gles2.rs)
# ═══════════════════════════════════════════════════════════════════════

def _require_gles():
    if not _HAS_GLES:
        raise OSError('Full GLES native bindings not available')


# ── Context (full backend) ──

def gles_init():
    """Initialise the full GLES 2.0 context."""
    _require_gles()
    return _cam.gles_init()


def gles_shutdown():
    """Release the full GLES 2.0 context."""
    if _HAS_GLES:
        _cam.gles_shutdown()


# ── State ──

def enable(cap):
    """glEnable — enable a capability (BLEND, DEPTH_TEST, etc.)."""
    if _HAS_GLES:
        _cam.gles_enable(int(cap))


def disable(cap):
    """glDisable — disable a capability."""
    if _HAS_GLES:
        _cam.gles_disable(int(cap))


def blend_func(sfactor, dfactor):
    """glBlendFunc."""
    if _HAS_GLES:
        _cam.gles_blend_func(int(sfactor), int(dfactor))


def blend_func_separate(src_rgb, dst_rgb, src_a, dst_a):
    """glBlendFuncSeparate."""
    if _HAS_GLES:
        _cam.gles_blend_func_separate(int(src_rgb), int(dst_rgb), int(src_a), int(dst_a))


def blend_equation(mode):
    """glBlendEquation."""
    if _HAS_GLES:
        _cam.gles_blend_equation(int(mode))


def blend_color(r, g, b, a):
    """glBlendColor."""
    if _HAS_GLES:
        _cam.gles_blend_color(float(r), float(g), float(b), float(a))


def color_mask(r, g, b, a):
    """glColorMask."""
    if _HAS_GLES:
        _cam.gles_color_mask(int(r), int(g), int(b), int(a))


def depth_func(func):
    """glDepthFunc."""
    if _HAS_GLES:
        _cam.gles_depth_func(int(func))


def depth_mask(flag):
    """glDepthMask."""
    if _HAS_GLES:
        _cam.gles_depth_mask(int(flag))


def depth_rangef(n, f):
    """glDepthRangef."""
    if _HAS_GLES:
        _cam.gles_depth_rangef(float(n), float(f))


def stencil_func(func, ref, mask):
    """glStencilFunc."""
    if _HAS_GLES:
        _cam.gles_stencil_func(int(func), int(ref), int(mask))


def stencil_op(sfail, dpfail, dppass):
    """glStencilOp."""
    if _HAS_GLES:
        _cam.gles_stencil_op(int(sfail), int(dpfail), int(dppass))


def stencil_mask(mask):
    """glStencilMask."""
    if _HAS_GLES:
        _cam.gles_stencil_mask(int(mask))


def cull_face(mode):
    """glCullFace."""
    if _HAS_GLES:
        _cam.gles_cull_face(int(mode))


def front_face(mode):
    """glFrontFace."""
    if _HAS_GLES:
        _cam.gles_front_face(int(mode))


def line_width(w):
    """glLineWidth."""
    if _HAS_GLES:
        _cam.gles_line_width(float(w))


def polygon_offset(factor, units):
    """glPolygonOffset."""
    if _HAS_GLES:
        _cam.gles_polygon_offset(float(factor), float(units))


def clear_depthf(d):
    """glClearDepthf."""
    if _HAS_GLES:
        _cam.gles_clear_depthf(float(d))


def clear_stencil(s):
    """glClearStencil."""
    if _HAS_GLES:
        _cam.gles_clear_stencil(int(s))


# ── Shader / Program ──

def create_shader(shader_type):
    """glCreateShader — returns shader id."""
    _require_gles()
    return _cam.gles_create_shader(int(shader_type))


def delete_shader(shader):
    """glDeleteShader."""
    if _HAS_GLES:
        _cam.gles_delete_shader(int(shader))


def shader_source(shader, source):
    """glShaderSource — set shader GLSL source string."""
    _require_gles()
    if isinstance(source, str):
        source = source.encode('utf-8')
    _cam.gles_shader_source(int(shader), source, len(source))


def compile_shader(shader):
    """glCompileShader."""
    _require_gles()
    _cam.gles_compile_shader(int(shader))


def get_shaderiv(shader, pname):
    """glGetShaderiv — query shader parameter (COMPILE_STATUS, etc.)."""
    _require_gles()
    return _cam.gles_get_shaderiv(int(shader), int(pname))


def create_program():
    """glCreateProgram — returns program id."""
    _require_gles()
    return _cam.gles_create_program()


def delete_program(program):
    """glDeleteProgram."""
    if _HAS_GLES:
        _cam.gles_delete_program(int(program))


def attach_shader(program, shader):
    """glAttachShader."""
    _require_gles()
    _cam.gles_attach_shader(int(program), int(shader))


def link_program(program):
    """glLinkProgram."""
    _require_gles()
    _cam.gles_link_program(int(program))


def use_program(program):
    """glUseProgram."""
    if _HAS_GLES:
        _cam.gles_use_program(int(program))


def get_programiv(program, pname):
    """glGetProgramiv — query program parameter (LINK_STATUS, etc.)."""
    _require_gles()
    return _cam.gles_get_programiv(int(program), int(pname))


def get_attrib_location(program, name):
    """glGetAttribLocation — returns attribute location or -1."""
    _require_gles()
    if isinstance(name, str):
        name = name.encode('utf-8')
    return _cam.gles_get_attrib_location(int(program), name, len(name))


def get_uniform_location(program, name):
    """glGetUniformLocation — returns uniform location or -1."""
    _require_gles()
    if isinstance(name, str):
        name = name.encode('utf-8')
    return _cam.gles_get_uniform_location(int(program), name, len(name))


# ── Uniforms ──

def uniform1f(loc, v0):
    """glUniform1f."""
    if _HAS_GLES:
        _cam.gles_uniform1f(int(loc), float(v0))


def uniform2f(loc, v0, v1):
    """glUniform2f."""
    if _HAS_GLES:
        _cam.gles_uniform2f(int(loc), float(v0), float(v1))


def uniform3f(loc, v0, v1, v2):
    """glUniform3f."""
    if _HAS_GLES:
        _cam.gles_uniform3f(int(loc), float(v0), float(v1), float(v2))


def uniform4f(loc, v0, v1, v2, v3):
    """glUniform4f."""
    if _HAS_GLES:
        _cam.gles_uniform4f(int(loc), float(v0), float(v1), float(v2), float(v3))


def uniform1i(loc, v0):
    """glUniform1i."""
    if _HAS_GLES:
        _cam.gles_uniform1i(int(loc), int(v0))


def uniform_matrix4fv(loc, count, transpose, data):
    """glUniformMatrix4fv.

    *data* should be a list/tuple of floats or a bytes buffer of packed f32.
    """
    _require_gles()
    if isinstance(data, (list, tuple)):
        data = _struct.pack('<%df' % len(data), *data)
    _cam.gles_uniform_matrix4fv(int(loc), int(count), int(transpose), data)


# ── Buffer Objects ──

def gen_buffers(n=1):
    """glGenBuffers — returns a list of buffer IDs."""
    _require_gles()
    ids = bytearray(n * 4)
    _cam.gles_gen_buffers(int(n), ids)
    return list(_struct.unpack('<%dI' % n, ids))


def delete_buffers(ids):
    """glDeleteBuffers."""
    if _HAS_GLES:
        if isinstance(ids, int):
            ids = [ids]
        buf = _struct.pack('<%dI' % len(ids), *ids)
        _cam.gles_delete_buffers(len(ids), buf)


def bind_buffer(target, buffer):
    """glBindBuffer."""
    if _HAS_GLES:
        _cam.gles_bind_buffer(int(target), int(buffer))


def buffer_data(target, data, usage=STATIC_DRAW):
    """glBufferData — upload data to bound buffer.

    *data* can be bytes or a list of floats (packed as f32).
    """
    _require_gles()
    if isinstance(data, (list, tuple)):
        data = _struct.pack('<%df' % len(data), *data)
    _cam.gles_buffer_data(int(target), len(data), data, int(usage))


def buffer_sub_data(target, offset, data):
    """glBufferSubData — update a sub-range of a buffer."""
    _require_gles()
    if isinstance(data, (list, tuple)):
        data = _struct.pack('<%df' % len(data), *data)
    _cam.gles_buffer_sub_data(int(target), int(offset), len(data), data)


# ── Vertex Attributes ──

def enable_vertex_attrib_array(index):
    """glEnableVertexAttribArray."""
    if _HAS_GLES:
        _cam.gles_enable_vertex_attrib_array(int(index))


def disable_vertex_attrib_array(index):
    """glDisableVertexAttribArray."""
    if _HAS_GLES:
        _cam.gles_disable_vertex_attrib_array(int(index))


def vertex_attrib_pointer(index, size, type_, normalized, stride, offset):
    """glVertexAttribPointer."""
    _require_gles()
    _cam.gles_vertex_attrib_pointer(int(index), int(size), int(type_),
                                    int(normalized), int(stride), int(offset))


# ── Textures ──

def gen_textures(n=1):
    """glGenTextures — returns a list of texture IDs."""
    _require_gles()
    ids = bytearray(n * 4)
    _cam.gles_gen_textures(int(n), ids)
    return list(_struct.unpack('<%dI' % n, ids))


def delete_textures(ids):
    """glDeleteTextures."""
    if _HAS_GLES:
        if isinstance(ids, int):
            ids = [ids]
        buf = _struct.pack('<%dI' % len(ids), *ids)
        _cam.gles_delete_textures(len(ids), buf)


def bind_texture(target, texture):
    """glBindTexture."""
    if _HAS_GLES:
        _cam.gles_bind_texture(int(target), int(texture))


def active_texture(unit):
    """glActiveTexture."""
    if _HAS_GLES:
        _cam.gles_active_texture(int(unit))


def tex_image_2d(target, level, internal_format, width, height, border,
                 format_, type_, data=None):
    """glTexImage2D — upload pixel data to a 2D texture."""
    _require_gles()
    if isinstance(data, (list, tuple)):
        data = bytes(data)
    dlen = len(data) if data else 0
    _cam.gles_tex_image_2d(int(target), int(level), int(internal_format),
                           int(width), int(height), int(border),
                           int(format_), int(type_),
                           data, dlen)


def tex_parameteri(target, pname, param):
    """glTexParameteri."""
    if _HAS_GLES:
        _cam.gles_tex_parameteri(int(target), int(pname), int(param))


def generate_mipmap(target):
    """glGenerateMipmap."""
    if _HAS_GLES:
        _cam.gles_generate_mipmap(int(target))


def pixel_storei(pname, param):
    """glPixelStorei — PACK_ALIGNMENT / UNPACK_ALIGNMENT (1, 2, 4 or 8)."""
    if _HAS_GLES:
        _cam.gles_pixel_storei(int(pname), int(param))


def read_pixels(x, y, w, h, format_=None, type_=None):
    """glReadPixels — returns a bytearray of w*h*4 bytes (RGBA8)."""
    _require_gles()
    if format_ is None:
        format_ = RGBA
    if type_ is None:
        type_ = UNSIGNED_BYTE
    buf = bytearray(int(w) * int(h) * 4)
    _cam.gles_read_pixels(int(x), int(y), int(w), int(h),
                          int(format_), int(type_), buf, len(buf))
    return buf


def bind_buffer_base(target, index, buffer):
    """glBindBufferBase — indexed binding (e.g. GL_SHADER_STORAGE_BUFFER)."""
    if _HAS_GLES:
        _cam.gles_bind_buffer_base(int(target), int(index), int(buffer))


def dispatch_compute(num_groups_x, num_groups_y=1, num_groups_z=1):
    """glDispatchCompute."""
    if _HAS_GLES:
        _cam.gles_dispatch_compute(int(num_groups_x), int(num_groups_y),
                                   int(num_groups_z))


def memory_barrier(barriers):
    """glMemoryBarrier."""
    if _HAS_GLES:
        _cam.gles_memory_barrier(int(barriers))


# ── Framebuffer Objects ──

def gen_framebuffers(n=1):
    """glGenFramebuffers — returns a list of FBO IDs."""
    _require_gles()
    ids = bytearray(n * 4)
    _cam.gles_gen_framebuffers(int(n), ids)
    return list(_struct.unpack('<%dI' % n, ids))


def bind_framebuffer(target, fb):
    """glBindFramebuffer."""
    if _HAS_GLES:
        _cam.gles_bind_framebuffer(int(target), int(fb))


def framebuffer_texture_2d(target, attachment, tex_target, texture, level=0):
    """glFramebufferTexture2D."""
    _require_gles()
    _cam.gles_framebuffer_texture_2d(int(target), int(attachment),
                                     int(tex_target), int(texture), int(level))


def check_framebuffer_status(target=FRAMEBUFFER):
    """glCheckFramebufferStatus."""
    _require_gles()
    return _cam.gles_check_framebuffer_status(int(target))


# ── Renderbuffer Objects ──

def gen_renderbuffers(n=1):
    """glGenRenderbuffers — returns a list of RBO IDs."""
    _require_gles()
    ids = bytearray(n * 4)
    _cam.gles_gen_renderbuffers(int(n), ids)
    return list(_struct.unpack('<%dI' % n, ids))


def bind_renderbuffer(target, rbo):
    """glBindRenderbuffer."""
    if _HAS_GLES:
        _cam.gles_bind_renderbuffer(int(target), int(rbo))


def renderbuffer_storage(target, internal_format, width, height):
    """glRenderbufferStorage."""
    _require_gles()
    _cam.gles_renderbuffer_storage(int(target), int(internal_format),
                                   int(width), int(height))


# ── Draw calls ──

def draw_arrays_gles(mode, first, count):
    """glDrawArrays (full API with first/count)."""
    if _HAS_GLES:
        _cam.gles_draw_arrays(int(mode), int(first), int(count))


def draw_elements(mode, count, type_, offset=0):
    """glDrawElements."""
    if _HAS_GLES:
        _cam.gles_draw_elements(int(mode), int(count), int(type_), int(offset))


def draw_arrays_instanced(mode, first, count, instance_count):
    """glDrawArraysInstanced (ES 3.0)."""
    if _HAS_GLES:
        _cam.gles_draw_arrays_instanced(int(mode), int(first), int(count), int(instance_count))


# ── VAO (ES 3.0) ──

def gen_vertex_arrays(n=1):
    """glGenVertexArrays — returns a list of VAO IDs."""
    _require_gles()
    ids = bytearray(n * 4)
    _cam.gles_gen_vertex_arrays(int(n), ids)
    return list(_struct.unpack('<%dI' % n, ids))


def bind_vertex_array(vao):
    """glBindVertexArray."""
    if _HAS_GLES:
        _cam.gles_bind_vertex_array(int(vao))


# ── Sync ──

def flush():
    """glFlush."""
    if _HAS_GLES:
        _cam.gles_flush()


def finish():
    """glFinish."""
    if _HAS_GLES:
        _cam.gles_finish()


# ── Query ──

def get_error():
    """glGetError — returns the current GL error code."""
    if _HAS_GLES:
        return _cam.gles_get_error()
    return NO_ERROR


def get_integerv(pname):
    """glGetIntegerv — query an integer GL state variable."""
    if _HAS_GLES:
        return _cam.gles_get_integerv(int(pname))
    return 0
