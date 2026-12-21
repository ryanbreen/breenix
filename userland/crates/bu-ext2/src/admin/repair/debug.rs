use super::*;
use std::io::BufRead;

fn num(s: &[u8]) -> Result<usize> {
    number(OsStr::from_bytes(s))
}
fn words(line: &[u8]) -> Result<Vec<Vec<u8>>> {
    let mut result = Vec::new();
    let mut word = Vec::new();
    let mut quoted = false;
    let mut started = false;
    for &c in line {
        if c == b'"' {
            quoted = !quoted;
            started = true
        } else if !quoted && c.is_ascii_whitespace() {
            if started {
                result.push(std::mem::take(&mut word));
                started = false
            }
        } else {
            word.push(c);
            started = true
        }
    }
    if quoted {
        return Err(Error::other("unterminated quote"));
    }
    if started {
        result.push(word)
    }
    Ok(result)
}

impl Disk {
    fn fast_link<'a>(&self, inode: &'a [u8]) -> Option<&'a [u8]> {
        let len = long(inode, 4);
        let acl_sectors = if long(inode, 104) == 0 { 0 } else { self.size / 512 };
        (word(inode, 0) >> 12 == 10 && len <= 60 && long(inode, 28) == acl_sectors)
            .then(|| &inode[40..40 + len])
    }
    fn pointers(&self, f: &mut File, inode: &[u8]) -> Result<Vec<usize>> {
        if self.fast_link(inode).is_some() {
            return Ok(Vec::new());
        }
        let n = long(inode, 4).div_ceil(self.size);
        if n > 12 + self.size / 4 || (word(inode, 0) >> 12 == 8 && long(inode, 108) != 0) {
            return Err(Error::other("file exceeds single-indirect addressing"));
        }
        let mut blocks: Vec<_> = (0..n.min(12)).map(|i| long(inode, 40 + i * 4)).collect();
        if n > 12 {
            let ind = long(inode, 88);
            if ind == 0 {
                blocks.resize(n, 0)
            } else {
                let indirect = self.block(f, ind)?;
                blocks.extend((0..n - 12).map(|i| long(&indirect, i * 4)))
            }
        }
        if blocks.iter().any(|&b| b >= self.blocks) {
            return Err(bad());
        }
        Ok(blocks)
    }
    fn entries(&self, f: &mut File, n: usize) -> Result<Vec<(usize, Vec<u8>, usize)>> {
        let inode = self.inode(f, n)?;
        if word(&inode, 0) >> 12 != 4 {
            return Err(Error::other("not a directory"));
        }
        let mut result = Vec::new();
        for block in self.pointers(f, &inode)? {
            if block == 0 {
                return Err(bad());
            }
            let b = self.block(f, block)?;
            let mut i = 0;
            while i < self.size {
                if i + 8 > self.size {
                    return Err(bad());
                }
                let rec = word(&b, i + 4);
                let len = b[i + 6] as usize;
                if rec < 8 + len || rec % 4 != 0 || i + rec > self.size {
                    return Err(bad());
                }
                let ino = long(&b, i);
                if ino > 0 {
                    result.push((ino, b[i + 8..i + 8 + len].to_vec(), rec))
                }
                i += rec;
            }
        }
        Ok(result)
    }
    fn resolve(&self, f: &mut File, cwd: usize, s: &[u8]) -> Result<Option<usize>> {
        if let Some(ino) = s.strip_prefix(b"<").and_then(|s| s.strip_suffix(b">")) {
            return num(ino).map(Some);
        }
        let mut n = if s.starts_with(b"/") { 2 } else { cwd };
        for name in s.split(|&v| v == b'/').filter(|v| !v.is_empty()) {
            let Some((ino, _, _)) = self
                .entries(f, n)?
                .into_iter()
                .find(|(_, v, _)| v == name)
            else {
                let mut err = io::stderr().lock();
                err.write_all(s)?;
                writeln!(err, ": File not found by ext2_lookup ")?;
                return Ok(None);
            };
            n = ino;
        }
        Ok(Some(n))
    }
    fn stat(&self, f: &mut File, n: usize, out: &mut impl Write) -> Result<()> {
        let b = self.inode(f, n)?;
        let mode = word(&b, 0);
        let kind = match mode >> 12 {
            4 => "directory",
            8 => "regular",
            10 => "symlink",
            _ => "special",
        };
        writeln!(
            out,
            "Inode: {n}   Type: {kind}    Mode:  {:04o}   Flags: 0x{:x}",
            mode & 4095,
            long(&b, 32)
        )?;
        let extra = if b.len() > 128 { word(&b, 128) } else { 0 };
        if 128 + extra > b.len() {
            return Err(bad());
        }
        write!(out, "Generation: {}    Version: 0x", long(&b, 100))?;
        if extra >= 28 {
            write!(out, "{:08x}:", long(&b, 152))?;
        }
        writeln!(out, "{:08x}", long(&b, 36))?;
        write!(out, "User: {:5}   Group: {:5}", word(&b, 2), word(&b, 24))?;
        if extra >= 32 {
            write!(out, "   Project: {:5}", long(&b, 156))?;
        }
        writeln!(out, "   Size: {}", long(&b, 4))?;
        writeln!(
            out,
            "File ACL: {}\nLinks: {}   Blockcount: {}",
            long(&b, 104),
            word(&b, 26),
            long(&b, 28)
        )?;
        writeln!(
            out,
            "Fragment:  Address: {}    Number: {}    Size: {}",
            long(&b, 112),
            b[116],
            b[117]
        )?;
        let zone = zone();
        for (key, at, sub) in [("ctime", 12, 132), ("atime", 8, 140), ("mtime", 16, 136), ("crtime", 144, 148)] {
            if at + 4 > 128 + extra {
                continue;
            }
            let sec = long(&b, at);
            let mut seconds = sec as i64;
            if sub + 4 <= 128 + extra {
                let raw = long(&b, sub);
                seconds = sec as i32 as i64 + (((raw & 3) as i64) << 32);
                write!(out, "{key:>6}: 0x{sec:08x}:{raw:08x}")?;
            } else {
                write!(out, "{key}: 0x{sec:08x}")?;
            }
            let date = Timestamp::new(seconds, 0)
                .and_then(|t| zone.format(t, "%a %b %e %T %Y"))
                .map_err(|_| bad())?;
            writeln!(out, " -- {date}")?;
        }
        if b.len() > 128 {
            writeln!(out, "Size of extra inode fields: {extra}")?;
        }
        if let Some(target) = self.fast_link(&b) {
            out.write_all(b"Fast link dest: \"")?;
            out.write_all(target)?;
            return writeln!(out, "\"");
        }
        let blocks = self.pointers(f, &b)?;
        let mut list = Vec::new();
        let mut total = 0;
        let mut i = 0;
        while i < blocks.len() {
            if i == 12 && long(&b, 88) != 0 {
                list.push(format!("(IND):{}", long(&b, 88)));
                total += 1;
            }
            let start = i;
            i += 1;
            if blocks[start] == 0 {
                continue;
            }
            while i < blocks.len() && i != 12 && blocks[i] == blocks[i - 1] + 1 {
                i += 1;
            }
            total += i - start;
            let end = i - 1;
            list.push(if start == end {
                format!("({start}):{}", blocks[start])
            } else {
                format!("({start}-{end}):{}-{}", blocks[start], blocks[end])
            });
        }
        writeln!(out, "BLOCKS:\n{}\nTOTAL: {total}\n", list.join(", "))
    }
}

struct Session {
    cwd: usize,
    path: Vec<u8>,
    writable: bool,
    changes: undo::Changes,
}
impl Session {
    fn request(
        &mut self,
        d: &mut Disk,
        f: &mut File,
        line: &[u8],
        out: &mut impl Write,
    ) -> Result<bool> {
        let parts = words(line)?;
        let args: Vec<_> = parts.iter().map(Vec::as_slice).collect();
        let Some((&cmd, rest)) = args.split_first() else {
            return Ok(true);
        };
        let arg = |i| {
            rest.get(i)
                .copied()
                .ok_or_else(|| Error::other("missing argument"))
        };
        match cmd{
            b"quit"|b"q"|b"exit"=>return Ok(false),
            b"help"|b"?"=>writeln!(out,"ls cd pwd stat cat dump blocks stats testb testi set_super_value set_inode_field quit")?,
            b"pwd"=>{
                write!(out,"[pwd]   INODE: {:6}  PATH: ",self.cwd)?;
                out.write_all(&self.path)?;
                writeln!(out,"\n[root]  INODE:      2  PATH: /")?;
            }
            b"cd"=>{
                let path=arg(0)?;
                let Some(n)=d.resolve(f,self.cwd,path)? else{return Ok(true)};
                if word(&d.inode(f,n)?,0)>>12!=4{return Err(bad())}
                self.cwd=n;
                if path.starts_with(b"/"){self.path.clear()}else if !self.path.ends_with(b"/"){self.path.push(b'/')}
                self.path.extend_from_slice(path);
            }
            b"ls"=>{
                let path=rest.iter().find(|s|!s.starts_with(b"-")).copied().unwrap_or(b"");
                let Some(n)=d.resolve(f,self.cwd,path)? else{return Ok(true)};
                let mut column=0;
                for (ino,name,rec) in d.entries(f,n)?{
                    if rest.contains(&b"-p".as_slice()){
                        let b=d.inode(f,ino)?;
                        let mode=word(&b,0);
                        write!(out,"/{ino}/{mode:06o}/{}/{}/",word(&b,2),word(&b,24))?;
                        out.write_all(&name)?;
                        write!(out,"/")?;
                        if mode>>12!=4{write!(out,"{}",long(&b,4))?}
                        writeln!(out,"/")?;
                    }else{
                        let prefix=format!(" {ino}  ({rec}) ");
                        let width=prefix.len()+name.len()+3;
                        if column!=0 && column+width>80{
                            writeln!(out)?;
                            column=0;
                        }
                        column+=width;
                        out.write_all(prefix.as_bytes())?;
                        out.write_all(&name)?;
                        write!(out,"   ")?;
                    }
                }
                writeln!(out)?;
            }
            b"stats"|b"show_super_stats"=>{d.header(out)?;if !rest.contains(&b"-h".as_slice()){d.groups(f,out,false,false)?}}
            b"stat"|b"cat"|b"dump"|b"blocks"|b"testi"|b"set_inode_field"|b"sif"=>{
                let Some(n)=d.resolve(f,self.cwd,arg(0)?)? else{return Ok(true)};
                let b=d.inode(f,n)?;
                match cmd {
                    b"stat"=>d.stat(f,n,out)?,
                    b"testi"=>{
                        let desc=d.descriptor(f,(n-1)/d.ipg)?;
                        let used=bit(&d.block(f,long(&desc,4))?,(n-1)%d.ipg);
                        writeln!(out,"Inode {n} is {}marked in use",if used{""}else{"not "})?;
                    }
                    b"sif"|b"set_inode_field"=>{
                        if !self.writable{return Err(Error::other("filesystem is read-only"))}
                        let offset=d.inode_offset(f,n)?;
                        let block=offset/d.size;
                        if let std::collections::btree_map::Entry::Vacant(v)=self.changes.entry(block){v.insert(d.block(f,block)?);}
                        let buf=self.changes.get_mut(&block).ok_or_else(bad)?;
                        let pos=offset%d.size;
                        let val=num(arg(2)?)?;
                        match arg(1)? {
                            b"uid"|b"gid"|b"links_count" if val<=65535=>{
                                let field=match arg(1)?{b"uid"=>2,b"gid"=>24,_=>26};
                                put(buf,pos+field,val)
                            }
                            b"generation" if val<=u32::MAX as usize=>put32(buf,pos+100,val),
                            _=>return Err(Error::other("unsupported inode field or value"))
                        }
                    }
                    _=>{
                        let blocks=d.pointers(f,&b)?;
                        let mut file=if cmd==b"dump"{Some(destination(f,OsStr::from_bytes(arg(1)?))?)}else{None};
                        if let Some(dest)=&file{dest.set_len(0)?}
                        if let Some(target)=d.fast_link(&b){
                            if let Some(dest)=&mut file{dest.write_all(target)?}
                            else if cmd==b"cat"{out.write_all(target)?}
                        }
                        let mut left=long(&b,4);
                        for block in blocks{
                            if cmd==b"blocks"{if block!=0{write!(out,"{block} ")?}continue}
                            let buf=if block==0{vec![0;d.size]}else{d.block(f,block)?};
                            let bytes=&buf[..left.min(d.size)];
                            if let Some(dest)=&mut file{dest.write_all(bytes)?}else{out.write_all(bytes)?}
                            left-=bytes.len()
                        }
                        if cmd==b"blocks"{writeln!(out)?}
                    }
                }
            }
            b"testb"=>{
                let n=num(arg(0)?)?;
                if n<d.first || n>=d.blocks{return Err(bad())}
                let desc=d.descriptor(f,(n-d.first)/d.per)?;
                let used=bit(&d.block(f,long(&desc,0))?,(n-d.first)%d.per);
                writeln!(out,"Block {n} {}marked in use",if used{""}else{"not "})?;
            }
            b"ssv"|b"set_super_value"=>{
                if !self.writable{return Err(Error::other("filesystem is read-only"))}
                match arg(0)?{
                    b"volume_name"=>store(&mut d.sb[120..136],arg(1)?),
                    b"last_mounted"=>store(&mut d.sb[136..200],arg(1)?),
                    b"mnt_count"|b"max_mnt_count"=>{
                        let v=num(arg(1)?)?;
                        if v>65535{return Err(bad())}
                        put(&mut d.sb,if arg(0)?==b"mnt_count"{52}else{54},v)
                    }
                    _=>return Err(Error::other("unsupported superblock field"))
                }
            }
            _=>return Err(Error::other("unknown request"))
        }
        Ok(true)
    }
}

pub(super) fn run(d: &mut Disk, f: &mut File, p: &Parsed<'_>, out: &mut impl Write) -> Result<()> {
    let mut session = Session {
        cwd: 2,
        path: vec![b'/'],
        writable: flag(p, "w") && !flag(p, "c"),
        changes: undo::Changes::new(),
    };
    let mut execute = |line: &[u8], out: &mut _| {
        match session.request(d, f, line, out) {
            Err(e) if e.kind() == io::ErrorKind::Other && e.raw_os_error().is_none() => {
                writeln!(io::stderr(), "debugfs: {e}")?;
                Ok(true)
            }
            result => result,
        }
    };
    if let Some(request) = value(p, "R") {
        execute(request.as_bytes(), out)?;
    } else {
        let script = value(p, "f");
        let input: Box<dyn Read> = match script {
            Some(s) if s != "-" => Box::new(File::open(s)?),
            _ => Box::new(io::stdin()),
        };
        let mut input = io::BufReader::new(input);
        loop {
            if script.is_none() {
                write!(out, "debugfs:  ")?;
                out.flush()?
            }
            let mut line = Vec::new();
            if input.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            if script.is_some() {
                write!(out, "debugfs: ")?;
                out.write_all(&line)?
            }
            if !execute(&line, out)? {
                break;
            }
        }
    }
    if session.writable {
        put32(&mut d.sb, 48, now()?);
        let block = 1024 / d.size;
        let mut sb = d.block(f, block)?;
        let start = 1024 % d.size;
        sb[start..start + 1024].copy_from_slice(&d.sb);
        session.changes.insert(block, sb);
        if let Some(log) = value(p, "z") {
            undo::save(log, f, d.size, &session.changes, &d.sb)?
        }
        for (block, data) in session.changes.into_iter().rev() {
            write(f, block * d.size, &data)?
        }
        f.sync_all()?;
    }
    Ok(())
}
