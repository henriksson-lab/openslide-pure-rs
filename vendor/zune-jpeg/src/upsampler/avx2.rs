/*
 * Copyright (c) 2025.
 *
 * This software is free software;
 *
 * You can redistribute it or modify it under terms of the MIT, Apache License or Zlib license
 */

//! The scalar functions, compiled for AVX2. They have no other condition for
//! being called than that the processor supports it.

use super::scalar;

#[target_feature(enable = "avx2")]
pub unsafe fn upsample_horizontal_avx2(
    input: &[i16], above: &[i16], below: &[i16], scratch: &mut [i16], top: &mut [i16],
    bottom: &mut [i16],
) {
    scalar::upsample_horizontal(input, above, below, scratch, top, bottom);
}

#[target_feature(enable = "avx2")]
pub unsafe fn upsample_vertical_avx2(
    input: &[i16], above: &[i16], below: &[i16], scratch: &mut [i16], top: &mut [i16],
    bottom: &mut [i16],
) {
    scalar::upsample_vertical(input, above, below, scratch, top, bottom);
}

#[target_feature(enable = "avx2")]
pub unsafe fn upsample_hv_avx2(
    input: &[i16], above: &[i16], below: &[i16], scratch: &mut [i16], top: &mut [i16],
    bottom: &mut [i16],
) {
    scalar::upsample_hv(input, above, below, scratch, top, bottom);
}
