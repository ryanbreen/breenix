//! A shared mmap with write authority of a running image is refused with
//! ETXTBSY (docs/plans/e3-page-cache.md 10.3). The refusal must come before
//! `map_file` clears the destination, so a refused MAP_FIXED request leaves
//! the mapping it would have replaced; and the request keeps its descriptor's
//! open description, whose write access counts in the file's writers, until
//! the binding is published, so a close meanwhile cannot let an exec start
//! sharing the file's pages.
//!
//! The binding gate makes the early check final: mmap holds it shared from
//! before the check through `bind`, and `deny_write` rises from 0 only while
//! an exec holds it as its writer (`fs/vfs/exec.rs`, `with_image`).
const MMAP: &str = include_str!("../../../kernel/src/syscall/mmap.rs");
const FD: &str = include_str!("../../../kernel/src/ipc/fd.rs");

/// The item that starts at `start`, through its closing brace at column 0.
fn item<'a>(source: &'a str, start: &str) -> &'a str {
    let from = source.find(start).unwrap_or_else(|| panic!("missing {start}"));
    let rest = &source[from..];
    &rest[..rest.find("\n}\n").unwrap_or_else(|| panic!("unclosed {start}")) + 2]
}

/// `source` without its line comments.
fn code(source: &str) -> String {
    source
        .lines()
        .map(|line| line.split_once("//").map_or(line, |(code, _)| code))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_running_image_is_refused_before_the_destination_is_cleared() {
    let map_file = code(item(MMAP, "fn map_file("));
    let clear = map_file.find("clear_for_mapping(").expect("map_file clears its destination");
    let refusal = map_file.find(".refuse_text_busy(").unwrap_or(usize::MAX);
    assert!(
        refusal < clear,
        "map_file clears the destination before it checks for a running image, so a refused MAP_FIXED loses the old mapping",
    );
}

fn compact(source: &str) -> String {
    source.chars().filter(|c| !c.is_whitespace()).collect()
}

#[test]
fn the_request_keeps_its_open_description_through_publication() {
    // The writer claim belongs to the shared open description. The request
    // takes a strong reference to exactly that description under the fd lookup.
    let fd = code(FD);
    let description = compact(item(&fd, "pub(crate) struct OpenFileDescription {"));
    assert!(description.contains("writer:spin::Once<crate::memory::file_map::WriteOpen>"));
    let open_description = compact(
        fd.split_once("fn open_description(&self)").unwrap().1
            .split_once("\n    }").unwrap().0,
    );
    assert_eq!(open_description, "->Arc<OpenFileDescription>{self.description.clone()");

    let mapping = code(item(MMAP, "struct FileMapping {"));
    assert!(compact(&mapping).contains("_description:Arc<OpenFileDescription>,"));
    let resolve = code(item(MMAP, "fn mapping_source("));
    assert_eq!(identifiers(&resolve, "descriptor").count(), 3);
    let resolve = compact(&resolve);
    // get_io is the table's own entry, less O_PATH handles (#3845).
    assert!(resolve.contains("letdescriptor=process.fd_table.get_io(fd).ok_or(bad_fd)?;"));
    assert!(resolve.ends_with(
        "letsource=file_mapping(&descriptor,length,prot,flags,offset)?;mark(3);Ok(MappingSource::Regular(source))}",
    ), "the regular source must come from the request's fd lookup");

    let file_mapping = code(item(MMAP, "fn file_mapping("));
    // The parameter, its kind, readable, mount_flags (the noexec EPERM),
    // writable, and open_description.
    assert_eq!(identifiers(&file_mapping, "descriptor").count(), 6);
    assert_eq!(identifiers(&file_mapping, "_description").count(), 1);
    let file_mapping = compact(&file_mapping);
    assert!(file_mapping.starts_with("fnfile_mapping(descriptor:&FileDescriptor,"));
    assert!(file_mapping.ends_with(
        "Ok(FileMapping{_description:descriptor.open_description(),file:file.clone(),may_write,noexec,})}",
    ), "file_mapping must return the live writer claim from its own descriptor");

    // The syscall hands the resolved FileMapping to map_file by shared
    // reference. map_file cannot move or replace the claim while publishing.
    let syscall = code(item(MMAP, "pub fn sys_mmap("));
    let syscall = compact(&syscall);
    assert_eq!(syscall.matches("mapping_source(").count(), 1);
    assert_eq!(syscall.matches("letfile=").count(), 1);
    // MAP_HUGETLB (K70) refuses after the descriptor resolves; any other
    // regular source is the request's own.
    assert!(syscall.contains(
        "matchmapping_source(fd,length,prot,flags,offset){Ok(_)ifhuge=>returnrefuse_huge(),\
         Ok(MappingSource::Regular(file))=>Some(file),",
    ));
    assert_eq!(syscall.matches("map_file(").count(), 1);
    assert!(syscall.contains("ifletSome(file)=file{returnmatchmap_file(&file,"));
    let map_file = code(item(MMAP, "fn map_file("));
    assert!(compact(&map_file).starts_with("fnmap_file(source:&FileMapping,"));
    // It is only borrowed: for the description's O_NOATIME after publication (#3948), and
    // for the mount that the mapping holds.
    assert_eq!(identifiers(&map_file, "_description").count(), 2);
    assert!(compact(&map_file).contains("binding.through(source._description.mount_pin())"));
    assert!(compact(&map_file).contains("published?;ifsource._description.updates_atime(){"));
}

/// Where `name` appears in `source` as a whole identifier.
fn identifiers<'a>(source: &'a str, name: &'a str) -> impl Iterator<Item = usize> + 'a {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    source.match_indices(name).map(|(at, _)| at).filter(move |at| {
        !source[..*at].chars().next_back().is_some_and(ident)
            && !source[at + name.len()..].chars().next().is_some_and(ident)
    })
}
