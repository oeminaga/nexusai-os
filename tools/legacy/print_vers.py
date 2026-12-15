with open("src/drivers/net_virtio.rs", "r") as f:
    text = f.read()

text = text.replace(
    'return Some(init_device(base));',
    'crate::drivers::uart::Uart::new().write_line(&alloc::format!("virtio version={}", r32(base, 0x004)));\n            return Some(init_device(base));'
)

with open("src/drivers/net_virtio.rs", "w") as f:
    f.write(text)
