//! Suite adapter: the shell built from this tree, not /bin/bsh. The image leaves it out.
#![forbid(unsafe_code)]

fn main() {
    libbsh::main();
}
