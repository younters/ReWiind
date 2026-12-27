fn current_efb_scale() -> u32 { return select(efb_scale, p.geometry.x, dynamic_copy); }
fn current_copy_step() -> u32 { return select(copy_step, p.geometry.y, dynamic_copy); }
fn current_frame_scale() -> u32 { return select(frame_scale, p.geometry.z, dynamic_copy); }
fn current_source_format() -> u32 { return select(source_format, p.formats.x, dynamic_copy); }
fn current_copy_format() -> u32 { return select(copy_format, p.formats.y, dynamic_copy); }
fn current_copy_control() -> u32 { return select(copy_control, p.geometry.w, dynamic_copy); }
fn current_copy_filter() -> bool { return select(copy_filter, (p.weights.x | p.weights.z) != 0u, dynamic_copy); }
