impl Target {
    /// Bind `b.id`, a target of this size, to scanout 0 and flush it whole. The kernel's
    /// binding is complete once the flush answered; no `PRESENT` is outstanding meanwhile.
    fn bind(&self, mut b: Binding) -> Result<(), i64> {
        let (w, h) = with_core(|c| c.resources.get(&b.id).filter(|r| !r.lost).map(|r| (r.width, r.height)))
            .flatten()
            .ok_or(EIO)?;
        with_core(|c| {
            c.hold_scanout(b.id)?;
            c.display.known = false;
            Ok::<_, i64>(())
        }).ok_or(ENODEV)??;
        exec_ok(|t| dev::set_scanout(t, self.context, b.id, w, h), self.context, &[b.id])?;
        let fence = with_core(|c| c.device_fence()).ok_or(ENODEV)?;
        let d = exec_ok(|t| dev::flush_resource(t, self.context, fence, b.id, w, h), self.context, &[b.id])?;
        if !d.matches_fence(fence) {
            return Err(EIO);
        }
        if b.fence == 0 {
            // The private screen has no userspace PRESENT. After its flush
            // completes, publish a fence in its context's sequence, rather than
            // exposing the raw device fence or claiming an unfenced binding.
            b.fence = with_core(|c| -> Result<u64, i64> {
                let ctx = c.contexts.get_mut(&self.context).ok_or(EIO)?;
                ctx.reserve_fence()?;
                ctx.issued += 1;
                let n = ctx.issued;
                ctx.early.insert_reserved(n, ());
                while ctx.early.remove(&(ctx.done_upto + 1)).is_some() { ctx.done_upto += 1; }
                Ok((u64::from(ctx.ns) << 32) | u64::from(n))
            }).ok_or(ENODEV)??;
        }
        b.answer = d.answer;
        display::restored(b)
    }
}
