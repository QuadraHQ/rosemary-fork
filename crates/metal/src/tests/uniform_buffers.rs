use super::*;

/// A structure read as a uniform buffer holds what the guest wrote by the
/// commit, at an offset such a buffer may start at and at one it may not.
#[test]
fn a_uniform_structure_holds_what_was_written_before_the_commit() {
    isolate_metal_fixture!();
    // SAFETY: the fixture's own process, before it makes a device.
    unsafe { std::env::set_var("ROSEMARY_METAL_UNIFORM_BUFFERS", "1") };
    let Some(device) = gpu_device() else {
        return;
    };
    let gpu = gpu_of(device).expect("a Vulkan device");
    const SOURCE: &str = "#include <metal_stdlib>\n\
        using namespace metal;\n\
        struct Values { uint4 first; uint4 second; };\n\
        kernel void add(constant Values& values [[buffer(0)]], device uint* out [[buffer(1)]]) {\n\
            out[0] = values.first.x + values.second.w;\n\
        }";
    const ALIGNED: u64 = 256;
    const UNALIGNED: u64 = ALIGNED + 16;
    if gpu.uniform_alignment <= 1 || UNALIGNED.is_multiple_of(gpu.uniform_alignment) {
        eprintln!("skipped: this device's uniform buffers may start anywhere");
        return;
    }
    let library = source_library(device, SOURCE);
    for offset in [ALIGNED, UNALIGNED] {
        let values = buffer_with_bytes(device, &[0; 512]);
        let out = buffer_with_bytes(device, &[0; 4]);
        // SAFETY: objects this test made, sent the selectors they implement;
        // both words are inside the 512-byte buffer.
        unsafe {
            let write = |first: u32, second: u32| {
                let contents = object::body::<resource::Buffer>(values).inner.contents;
                let words = contents.add(offset as usize).cast::<u32>();
                words.write_unaligned(first);
                words.add(7).write_unaligned(second);
            };
            write(1, 2);
            let name = foundation::string::from_str("add");
            let function = new_function_with_name(library, std::ptr::null(), name);
            let mut error = std::ptr::null_mut();
            let state = new_compute_pipeline(device, std::ptr::null(), function, &mut error);
            assert!(!state.is_null());
            let command = send(new_command_queue(device, std::ptr::null()), "commandBuffer");
            let encoder = send(command, "computeCommandEncoder");
            send_with_object(encoder, "setComputePipelineState:", state);
            set_buffer_at(encoder, values, offset, 0);
            set_buffer_at(encoder, out, 0, 1);
            dispatch(encoder, 1);
            send_void(encoder, "endEncoding");
            write(30, 4);
            send_void(command, "commit");
            send_void(command, "waitUntilCompleted");
        }
        assert_eq!(buffer_bytes(out, 4), 34u32.to_le_bytes(), "offset {offset}");
    }
}
