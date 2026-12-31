//! Buffer calls a threaded GL driver would stop its own thread for.
//!
//! Mesa runs a program's GL on a second thread, and waits for it wherever a
//! call has to answer something. One such call per draw is enough to leave that
//! thread with no work at all, so two of them are answered here:
//!
//! - whether an element array buffer is bound, which [`draw_elements`] needs
//!   before every draw, is remembered from the calls that bind one;
//! - an unsynchronized write to a uniform buffer is made through a mapping that
//!   is kept (`GL_ARB_buffer_storage`), where [`PERSISTENT_UNIFORMS`] asks for
//!   it. It is not the default because storage that can be kept mapped cannot be
//!   given another size: a program that resizes a uniform buffer needs it off.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::{Mutex, MutexGuard, OnceLock};

use crate::driver::Entry;

/// `ROSEMARY_GL_PERSISTENT_UNIFORMS`: keep uniform buffers mapped.
pub const PERSISTENT_UNIFORMS: &str = "ROSEMARY_GL_PERSISTENT_UNIFORMS";

const ELEMENT_ARRAY_BUFFER: u32 = 0x8893;
const ELEMENT_ARRAY_BUFFER_BINDING: u32 = 0x8895;
const VERTEX_ARRAY_BINDING: u32 = 0x85B5;
const UNIFORM_BUFFER: u32 = 0x8A11;
const UNIFORM_BUFFER_BINDING: u32 = 0x8A28;
const BUFFER_IMMUTABLE_STORAGE: u32 = 0x821F;

const MAP_READ: u32 = 0x0001;
const MAP_WRITE: u32 = 0x0002;
const MAP_INVALIDATE_RANGE: u32 = 0x0004;
const MAP_UNSYNCHRONIZED: u32 = 0x0020;
const MAP_PERSISTENT: u32 = 0x0040;
const MAP_COHERENT: u32 = 0x0080;
const DYNAMIC_STORAGE: u32 = 0x0100;

/// Offsets below this are never a client array's address.
const LOWEST_CLIENT_POINTER: usize = 0x1_0000;

type MapBufferRange = unsafe extern "C" fn(u32, isize, isize, u32) -> *mut c_void;

// SAFETY: each prototype is the one `<OpenGL/gl3.h>` gives the name, or for
// `glBufferStorage` and `glInvalidateBufferData` the GL specification does.
static DRAW_ELEMENTS: Entry<unsafe extern "C" fn(u32, i32, u32, *const c_void)> =
    unsafe { Entry::new(c"glDrawElements") };
static GET_INTEGERV: Entry<unsafe extern "C" fn(u32, *mut i32)> =
    unsafe { Entry::new(c"glGetIntegerv") };
static BIND_BUFFER: Entry<unsafe extern "C" fn(u32, u32)> = unsafe { Entry::new(c"glBindBuffer") };
static BIND_BUFFER_BASE: Entry<unsafe extern "C" fn(u32, u32, u32)> =
    unsafe { Entry::new(c"glBindBufferBase") };
static BIND_BUFFER_RANGE: Entry<unsafe extern "C" fn(u32, u32, u32, isize, isize)> =
    unsafe { Entry::new(c"glBindBufferRange") };
static BUFFER_DATA: Entry<unsafe extern "C" fn(u32, isize, *const c_void, u32)> =
    unsafe { Entry::new(c"glBufferData") };
static BUFFER_SUB_DATA: Entry<unsafe extern "C" fn(u32, isize, isize, *const c_void)> =
    unsafe { Entry::new(c"glBufferSubData") };
static BUFFER_STORAGE: Entry<unsafe extern "C" fn(u32, isize, *const c_void, u32)> =
    unsafe { Entry::new(c"glBufferStorage") };
static INVALIDATE_BUFFER_DATA: Entry<unsafe extern "C" fn(u32)> =
    unsafe { Entry::new(c"glInvalidateBufferData") };
static GET_BUFFER_PARAMETERIV: Entry<unsafe extern "C" fn(u32, u32, *mut i32)> =
    unsafe { Entry::new(c"glGetBufferParameteriv") };
static MAP_BUFFER_RANGE: Entry<MapBufferRange> = unsafe { Entry::new(c"glMapBufferRange") };
static MAP_BUFFER: Entry<unsafe extern "C" fn(u32, u32) -> *mut c_void> =
    unsafe { Entry::new(c"glMapBuffer") };
static UNMAP_BUFFER: Entry<unsafe extern "C" fn(u32) -> u8> =
    unsafe { Entry::new(c"glUnmapBuffer") };
static DELETE_BUFFERS: Entry<unsafe extern "C" fn(i32, *const u32)> =
    unsafe { Entry::new(c"glDeleteBuffers") };
static BIND_VERTEX_ARRAY: Entry<unsafe extern "C" fn(u32)> =
    unsafe { Entry::new(c"glBindVertexArray") };
static POP_CLIENT_ATTRIB: Entry<unsafe extern "C" fn()> =
    unsafe { Entry::new(c"glPopClientAttrib") };

/// What this thread knows of its current context's bindings. Known only until
/// the thread next makes a context current, this one again included: another
/// thread may have had it in between.
#[derive(Clone, Copy)]
struct Bindings {
    made_current: u64,
    group: usize,
    has_elements: bool,
    uniform: Option<u32>,
}

thread_local! {
    static BINDINGS: Cell<Bindings> = const {
        Cell::new(Bindings { made_current: 0, group: 0, has_elements: false, uniform: None })
    };
}

fn bindings() -> Bindings {
    let made_current = sdl3::video::gl_times_made_current();
    let known = BINDINGS.get();
    if known.made_current == made_current {
        return known;
    }
    let fresh = Bindings {
        made_current,
        group: crate::surface::share_group(),
        has_elements: false,
        uniform: None,
    };
    BINDINGS.set(fresh);
    fresh
}

fn bound(target: u32, buffer: u32) {
    match target {
        ELEMENT_ARRAY_BUFFER => BINDINGS.set(Bindings {
            has_elements: buffer != 0,
            ..bindings()
        }),
        UNIFORM_BUFFER => BINDINGS.set(Bindings {
            uniform: Some(buffer),
            ..bindings()
        }),
        _ => {}
    }
}

/// The bound vertex array may have changed, and its element array buffer with
/// it.
pub(crate) fn elements_unknown() {
    BINDINGS.set(Bindings {
        has_elements: false,
        ..bindings()
    });
}

/// The share group and name of the bound uniform buffer.
fn uniform() -> (usize, u32) {
    let known = bindings();
    let buffer = known.uniform.unwrap_or_else(|| {
        let mut buffer = 0;
        if let Some(get) = GET_INTEGERV.get() {
            // SAFETY: a writable int.
            unsafe { get(UNIFORM_BUFFER_BINDING, &mut buffer) };
        }
        bound(UNIFORM_BUFFER, buffer as u32);
        buffer as u32
    });
    (known.group, buffer)
}

/// A uniform buffer whose storage can be kept mapped.
struct Kept {
    group: usize,
    buffer: u32,
    size: isize,
    /// The mapping's address, or 0 while the driver has none.
    address: usize,
    /// Whether the program holds a pointer into the mapping.
    lent: bool,
}

static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());

fn kept() -> MutexGuard<'static, Vec<Kept>> {
    KEPT.lock().unwrap_or_else(|e| e.into_inner())
}

fn find(kept: &mut [Kept], (group, buffer): (usize, u32)) -> Option<&mut Kept> {
    kept.iter_mut()
        .find(|k| k.buffer == buffer && k.group == group)
}

fn keeps_uniforms() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os(PERSISTENT_UNIFORMS).is_some_and(|value| !value.is_empty() && value != "0")
    })
}

impl Kept {
    /// Give the mapping back to the driver, which then sees the buffer as the
    /// program left it: unmapped.
    ///
    /// # Safety
    ///
    /// This is the buffer bound to `GL_UNIFORM_BUFFER`.
    unsafe fn release(&mut self) {
        if std::mem::take(&mut self.address) != 0
            && let Some(unmap) = UNMAP_BUFFER.get()
        {
            // SAFETY: the mapping `lend` made.
            unsafe { unmap(UNIFORM_BUFFER) };
        }
        self.lent = false;
    }

    /// The address of `offset` in a mapping of the whole buffer, or `None` for a
    /// mapping the driver has to make.
    ///
    /// # Safety
    ///
    /// As [`Kept::release`].
    unsafe fn lend(&mut self, offset: isize, length: isize, access: u32) -> Option<*mut c_void> {
        if self.lent || !can_lend(self.size, offset, length, access) {
            return None;
        }
        if self.address == 0 {
            let map = MAP_BUFFER_RANGE.get()?;
            let access = MAP_WRITE | MAP_PERSISTENT | MAP_COHERENT;
            // SAFETY: storage made with these flags, and unmapped.
            self.address = unsafe { map(UNIFORM_BUFFER, 0, self.size, access) } as usize;
        }
        if self.address == 0 {
            return None;
        }
        self.lent = true;
        Some((self.address + offset as usize) as *mut c_void)
    }
}

/// Whether a mapping of the program's is a plain unsynchronized write, which a
/// coherent mapping of the whole buffer already is.
fn can_lend(size: isize, offset: isize, length: isize, access: u32) -> bool {
    let needed = MAP_WRITE | MAP_UNSYNCHRONIZED;
    access & needed == needed
        && access & !(needed | MAP_INVALIDATE_RANGE) == 0
        && offset >= 0
        && length > 0
        && offset.checked_add(length).is_some_and(|end| end <= size)
}

/// This module's replacement for `name`.
pub fn address(name: &str) -> Option<u64> {
    let f = match name {
        "glDrawElements" => draw_elements as *const (),
        "glBindBuffer" | "glBindBufferARB" => bind_buffer as *const (),
        "glDeleteBuffers" | "glDeleteBuffersARB" => delete_buffers as *const (),
        "glBindVertexArray" => bind_vertex_array as *const (),
        "glPopClientAttrib" => pop_client_attrib as *const (),
        _ if !keeps_uniforms() => return None,
        "glBindBufferBase" | "glBindBufferBaseEXT" => bind_buffer_base as *const (),
        "glBindBufferRange" | "glBindBufferRangeEXT" => bind_buffer_range as *const (),
        "glBufferData" | "glBufferDataARB" => buffer_data as *const (),
        "glMapBufferRange" => map_buffer_range as *const (),
        "glMapBuffer" | "glMapBufferARB" => map_buffer as *const (),
        "glUnmapBuffer" | "glUnmapBufferARB" => unmap_buffer as *const (),
        _ => return None,
    };
    Some(f as usize as u64)
}

/// Keep a malformed indexed draw from taking the host driver down with it.
///
/// Apple's GL treats `indices` as an offset whenever an element array buffer
/// is bound; Mesa dereferences a small offset as a client pointer when none is.
/// The diagnostic names the lost state instead of leaving a driver crash with
/// no GL error.
unsafe extern "C" fn draw_elements(mode: u32, count: i32, kind: u32, indices: *const c_void) {
    let Some(draw) = DRAW_ELEMENTS.get() else {
        return;
    };
    if !bindings().has_elements && (indices as usize) < LOWEST_CLIENT_POINTER {
        let Some(get) = GET_INTEGERV.get() else {
            return;
        };
        let (mut element, mut vao) = (0, 0);
        // SAFETY: writable ints, one value each.
        unsafe {
            get(ELEMENT_ARRAY_BUFFER_BINDING, &mut element);
            get(VERTEX_ARRAY_BINDING, &mut vao);
        }
        if element == 0 {
            eprintln!(
                "rosemary: OpenGL: glDrawElements has VAO {vao}, no element-array buffer, and \
                 offset {:#x}; draw skipped",
                indices as usize
            );
            return;
        }
        bound(ELEMENT_ARRAY_BUFFER, element as u32);
    }
    // SAFETY: the guest's call, passed on.
    unsafe { draw(mode, count, kind, indices) };
}

unsafe extern "C" fn bind_buffer(target: u32, buffer: u32) {
    if let Some(real) = BIND_BUFFER.get() {
        // SAFETY: the guest's call, passed on.
        unsafe { real(target, buffer) };
        bound(target, buffer);
    }
}

unsafe extern "C" fn bind_buffer_base(target: u32, index: u32, buffer: u32) {
    if let Some(real) = BIND_BUFFER_BASE.get() {
        // SAFETY: the guest's call, passed on.
        unsafe { real(target, index, buffer) };
        bound(target, buffer);
    }
}

unsafe extern "C" fn bind_buffer_range(
    target: u32,
    index: u32,
    buffer: u32,
    offset: isize,
    size: isize,
) {
    if let Some(real) = BIND_BUFFER_RANGE.get() {
        // SAFETY: the guest's call, passed on.
        unsafe { real(target, index, buffer, offset, size) };
        bound(target, buffer);
    }
}

unsafe extern "C" fn bind_vertex_array(array: u32) {
    if let Some(real) = BIND_VERTEX_ARRAY.get() {
        // SAFETY: the guest's call, passed on.
        unsafe { real(array) };
        elements_unknown();
    }
}

unsafe extern "C" fn pop_client_attrib() {
    if let Some(real) = POP_CLIENT_ATTRIB.get() {
        // SAFETY: the guest's call, passed on.
        unsafe { real() };
        elements_unknown();
    }
}

unsafe extern "C" fn delete_buffers(count: i32, buffers: *const u32) {
    let Some(real) = DELETE_BUFFERS.get() else {
        return;
    };
    let known = bindings();
    if count > 0 && !buffers.is_null() {
        // SAFETY: the guest's array holds `count` names.
        let names = unsafe { std::slice::from_raw_parts(buffers, count as usize) };
        if keeps_uniforms() {
            kept().retain(|k| k.group != known.group || !names.contains(&k.buffer));
        }
    }
    // SAFETY: the guest's call, passed on. Deleting a buffer unmaps it.
    unsafe { real(count, buffers) };
    BINDINGS.set(Bindings {
        has_elements: false,
        uniform: None,
        ..known
    });
}

/// Whether the bound uniform buffer already has storage of [`keep`]'s kind.
fn bound_storage_is_fixed() -> bool {
    let mut fixed = 0;
    if let Some(get) = GET_BUFFER_PARAMETERIV.get() {
        // SAFETY: a writable int.
        unsafe { get(UNIFORM_BUFFER, BUFFER_IMMUTABLE_STORAGE, &mut fixed) };
    }
    fixed != 0
}

/// Give the bound uniform buffer storage that can be kept mapped, or say that
/// the driver should make the ordinary kind.
///
/// # Safety
///
/// `data` is null or holds `size` bytes.
unsafe fn keep(size: isize, data: *const c_void) -> bool {
    let bound = uniform();
    if bound.1 == 0 {
        return false;
    }
    let mut kept = kept();
    if !bound_storage_is_fixed() {
        // A buffer of a share group since destroyed, whose handle and name are
        // in use again.
        kept.retain(|k| (k.group, k.buffer) != bound);
    }
    if let Some(old) = find(&mut kept, bound) {
        // SAFETY: the bound buffer.
        unsafe { old.release() };
        if old.size != size {
            eprintln!(
                "rosemary: OpenGL: uniform buffer {} was given {size} bytes after {}, which its \
                 storage cannot take; run with {PERSISTENT_UNIFORMS}=0",
                old.buffer, old.size
            );
            return false;
        }
        // The storage is this buffer's for good, so its contents are what the
        // program gave up.
        // SAFETY: the bound buffer, unmapped, and the guest's own bytes.
        unsafe {
            if let Some(invalidate) = INVALIDATE_BUFFER_DATA.get() {
                invalidate(UNIFORM_BUFFER);
            }
            if !data.is_null()
                && let Some(write) = BUFFER_SUB_DATA.get()
            {
                write(UNIFORM_BUFFER, 0, size, data);
            }
        }
        return true;
    }
    let Some(store) = BUFFER_STORAGE.get() else {
        return false;
    };
    if size <= 0 || !sdl3::video::gl_extension_supported(c"GL_ARB_buffer_storage") {
        return false;
    }
    let flags = MAP_READ | MAP_WRITE | MAP_PERSISTENT | MAP_COHERENT | DYNAMIC_STORAGE;
    // SAFETY: the guest's own size and bytes.
    unsafe { store(UNIFORM_BUFFER, size, data, flags) };
    kept.push(Kept {
        group: bound.0,
        buffer: bound.1,
        size,
        address: 0,
        lent: false,
    });
    true
}

unsafe extern "C" fn buffer_data(target: u32, size: isize, data: *const c_void, usage: u32) {
    // SAFETY: the guest's call.
    if target == UNIFORM_BUFFER && unsafe { keep(size, data) } {
        return;
    }
    if let Some(real) = BUFFER_DATA.get() {
        // SAFETY: the guest's call, passed on.
        unsafe { real(target, size, data, usage) };
    }
}

unsafe extern "C" fn map_buffer_range(
    target: u32,
    offset: isize,
    length: isize,
    access: u32,
) -> *mut c_void {
    if target == UNIFORM_BUFFER
        && let Some(buffer) = find(&mut kept(), uniform())
    {
        // SAFETY: the bound buffer.
        if let Some(address) = unsafe { buffer.lend(offset, length, access) } {
            return address;
        }
        if !buffer.lent {
            // SAFETY: the bound buffer.
            unsafe { buffer.release() };
        }
    }
    MAP_BUFFER_RANGE.get().map_or(std::ptr::null_mut(), |real| {
        // SAFETY: the guest's call, passed on.
        unsafe { real(target, offset, length, access) }
    })
}

unsafe extern "C" fn map_buffer(target: u32, access: u32) -> *mut c_void {
    if target == UNIFORM_BUFFER
        && let Some(buffer) = find(&mut kept(), uniform())
        && !buffer.lent
    {
        // SAFETY: the bound buffer.
        unsafe { buffer.release() };
    }
    MAP_BUFFER.get().map_or(std::ptr::null_mut(), |real| {
        // SAFETY: the guest's call, passed on.
        unsafe { real(target, access) }
    })
}

unsafe extern "C" fn unmap_buffer(target: u32) -> u8 {
    if target == UNIFORM_BUFFER
        && let Some(buffer) = find(&mut kept(), uniform())
    {
        if std::mem::take(&mut buffer.lent) {
            return 1;
        }
        // SAFETY: the bound buffer. The driver then answers for a buffer the
        // program has mapped itself, or not at all.
        if buffer.address != 0 {
            unsafe { buffer.release() };
        }
    }
    UNMAP_BUFFER.get().map_or(0, |real| {
        // SAFETY: the guest's call, passed on.
        unsafe { real(target) }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const WRITE: u32 = MAP_WRITE | MAP_UNSYNCHRONIZED | MAP_INVALIDATE_RANGE;

    #[test]
    fn only_unsynchronized_writes_inside_the_buffer_are_lent() {
        assert!(can_lend(1024, 0, 1024, WRITE));
        assert!(can_lend(1024, 960, 64, MAP_WRITE | MAP_UNSYNCHRONIZED));
        assert!(!can_lend(1024, 960, 65, WRITE));
        assert!(!can_lend(1024, -64, 64, WRITE));
        assert!(!can_lend(1024, 0, 0, WRITE));
        assert!(!can_lend(1024, isize::MAX, 64, WRITE));
        assert!(!can_lend(1024, 0, 64, MAP_WRITE | MAP_INVALIDATE_RANGE));
        assert!(!can_lend(1024, 0, 64, WRITE | MAP_READ));
        assert!(!can_lend(1024, 0, 64, WRITE | 0x0010));
    }

    #[test]
    fn a_buffer_is_its_share_groups() {
        let mut kept = [1, 2].map(|group| Kept {
            group,
            buffer: 7,
            size: group as isize,
            address: 0,
            lent: false,
        });
        assert_eq!(find(&mut kept, (2, 7)).map(|k| k.size), Some(2));
        assert!(find(&mut kept, (3, 7)).is_none());
        assert!(find(&mut kept, (1, 8)).is_none());
    }
}
