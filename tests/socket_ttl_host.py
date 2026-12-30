"""Execute production TTL parsing and copy-length helpers on the host."""
from pathlib import Path
import re
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
source = (ROOT / "kernel/src/socket/opts.rs").read_text()
def function(name):
    start = source.index("fn " + name + "(")
    opening = source.index("{", start)
    depth = 1
    end = opening + 1
    while depth:
        depth += (source[end] == "{") - (source[end] == "}")
        end += 1
    return source[start:end]
# The option numbers are the module's own, and what it takes from its neighbors is read from them.
constants = "\n".join(re.findall(r"^(?:pub )?const \w+: \w+ = [\w, ]+;$", source, re.M))
def neighbor(path, name):
    return re.search(rf"\bconst {name}: \w+ = (\d+);", (ROOT / path).read_text())[1]
code = "#![allow(dead_code)]\n" + constants + f"""
const EINVAL: i32 = 22;
const DEFAULT_TTL: u8 = {neighbor("kernel/src/net/ipv4.rs", "DEFAULT_TTL")};
const IFNAMSIZ: usize = {neighbor("kernel/src/net/interface.rs", "IFNAMSIZ")};
mod groups4 {{ pub const REQUEST: usize = {neighbor("kernel/src/socket/groups4.rs", "REQUEST")}; }}
mod ip_options {{ pub const MAX: usize = {neighbor("kernel/src/net/ip_options.rs", "MAX")}; }}
mod groups6 {{ pub const REQUEST: usize = {neighbor("kernel/src/socket/groups6.rs", "REQUEST")}; }}
struct PktInfo6; impl PktInfo6 {{ const SIZE: usize = 20; }}
struct OptBuf; impl OptBuf {{ const MAX: usize = {neighbor("kernel/src/socket/object.rs", "MAX")}; }}
"""
code += "\n".join(function(name) for name in ("is_small", "value_len", "result_len", "ttl_value", "int_or_byte", "int_value"))
code += r'''
fn main() {
    for room in 0..16 {
        let expected = if room < 4 { room.min(1) } else { 4 };
        assert_eq!(value_len(IPPROTO_IP, IP_TTL, room), expected);
        assert_eq!(result_len(IPPROTO_IP, IP_TTL, room, 4), Ok(expected));
        assert_eq!(value_len(IPPROTO_IP, IP_MTU_DISCOVER, room), expected);
        assert_eq!(result_len(IPPROTO_IP, IP_MTU, room, 4), Ok(expected));
        assert_eq!(result_len(SOL_SOCKET, 2, room, 4), Ok(room.min(4)));
        assert_eq!(value_len(IPPROTO_IPV6, 16, room), if room < 4 { 0 } else { 4 });
        assert_eq!(result_len(IPPROTO_IPV6, 16, room, 4), Ok(room.min(4)));
    }
    assert_eq!((value_len(IPPROTO_IPV6, IPV6_PKTINFO, 19), value_len(IPPROTO_IPV6, IPV6_PKTINFO, 64)), (4, 20));
    // ipv6(7)'s struct ipv6_mreq, and RFC 3542's 256 bits of an ICMPv6 filter.
    assert_eq!((value_len(IPPROTO_IPV6, IPV6_JOIN_GROUP, 19), value_len(IPPROTO_IPV6, IPV6_JOIN_GROUP, 64)), (4, 20));
    assert_eq!((value_len(IPPROTO_ICMPV6, ICMP6_FILTER, 31), value_len(IPPROTO_ICMPV6, ICMP6_FILTER, 64)), (4, 32));
    assert_eq!(ttl_value(&[42]), Ok(42));
    assert_eq!(ttl_value(&(-1i32).to_ne_bytes()), Ok(64));
    assert_eq!(ttl_value(&[0]), Err(22));
    assert_eq!(ttl_value(&256i32.to_ne_bytes()), Err(22));
}
'''
with tempfile.TemporaryDirectory() as tmp:
    path = Path(tmp)
    (path / "ttl.rs").write_text(code)
    subprocess.run(["rustc", "--edition=2021", "-Dwarnings", str(path / "ttl.rs"), "-o", str(path / "ttl")], check=True)
    subprocess.run([str(path / "ttl")], check=True)
print("TTL parsing and copy lengths passed")
