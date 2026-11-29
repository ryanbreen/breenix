// TCP and device consumers use the rest of the packet API in the kernel.
#[allow(dead_code)]
#[path = "../../../kernel/src/net/packet.rs"]
mod packet;

#[path = "tcp_receive_checks.rs"]
mod tcp;
