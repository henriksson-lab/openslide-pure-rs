/*
 * Copyright (c) 2023.
 *
 * This software is free software;
 *
 * You can redistribute it or modify it under terms of the MIT, Apache License or Zlib license
 */
#![allow(
    clippy::used_underscore_binding,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::used_underscore_items
)]

//! Up-sampling routines
//!
//! The main upsampling method is a bi-linear interpolation or a "triangle
//! filter " or libjpeg turbo `fancy_upsampling` which is a good compromise
//! between speed and visual quality
//!
//! # The filter
//! Each output pixel is made from `(3*A+B)/4` where A is the original
//! pixel closer to the output and B is the one further.
//!
//! ```text
//!+---+---+
//! | A | B |
//! +---+---+
//! +-+-+-+-+
//! | |P| | |
//! +-+-+-+-+
//! ```
//!
//! # Horizontal Bi-linear filter
//! ```text
//! |---+-----------+---+
//! |   |           |   |
//! | A | |p1 | p2| | B |
//! |   |           |   |
//! |---+-----------+---+
//!
//! ```
//! For a horizontal bi-linear it's trivial to implement,
//!
//! `A` becomes the input closest to the output.
//!
//! `B` varies depending on output.
//!  - For odd positions, input is the `next` pixel after A
//!  - For even positions, input is the `previous` value before A.
//!
//! We iterate in a classic 1-D sliding window with a window of 3.
//! For our sliding window approach, `A` is the 1st and `B` is either the 0th term or 2nd term
//! depending on position we are writing.(see scalar code).
//!
//! For vector code see module sse for explanation.
//!
//! # Vertical bi-linear.
//! Vertical up-sampling is a bit trickier.
//!
//! ```text
//! +----+----+
//! | A1 | A2 |
//! +----+----+
//! +----+----+
//! | p1 | p2 |
//! +----+-+--+
//! +----+-+--+
//! | p3 | p4 |
//! +----+-+--+
//! +----+----+
//! | B1 | B2 |
//! +----+----+
//! ```
//!
//! For `p1`
//! - `A1` is given a weight of `3` and `B1` is given a weight of 1.
//!
//! For `p3`
//! - `B1` is given a weight of `3` and `A1` is given a weight of 1
//!
//! # Horizontal vertical downsampling/chroma quartering.
//!
//! Carry out a vertical filter in the first pass, then a horizontal filter in the second pass.
use zune_core::options::DecoderOptions;

use crate::components::UpSampler;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[cfg(feature = "x86")]
mod avx2;
mod scalar;

// choose the best possible implementation for this platform
#[allow(unused_variables)]
pub fn choose_horizontal_samp_function(options: &DecoderOptions) -> UpSampler {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[cfg(feature = "x86")]
    if options.use_avx2() {
        return |input, above, below, scratch, top, bottom| {
            // SAFETY: `options.use_avx2()` only returns true if avx2 is supported.
            unsafe { avx2::upsample_horizontal_avx2(input, above, below, scratch, top, bottom) }
        };
    }
    scalar::upsample_horizontal
}

#[allow(unused_variables)]
pub fn choose_hv_samp_function(options: &DecoderOptions) -> UpSampler {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[cfg(feature = "x86")]
    if options.use_avx2() {
        return |input, above, below, scratch, top, bottom| {
            // SAFETY: `options.use_avx2()` only returns true if avx2 is supported.
            unsafe { avx2::upsample_hv_avx2(input, above, below, scratch, top, bottom) }
        };
    }
    scalar::upsample_hv
}

#[allow(unused_variables)]
pub fn choose_v_samp_function(options: &DecoderOptions) -> UpSampler {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[cfg(feature = "x86")]
    if options.use_avx2() {
        return |input, above, below, scratch, top, bottom| {
            // SAFETY: `options.use_avx2()` only returns true if avx2 is supported.
            unsafe { avx2::upsample_vertical_avx2(input, above, below, scratch, top, bottom) }
        };
    }
    scalar::upsample_vertical
}

/// Upsample nothing
pub fn upsample_no_op(
    _input: &[i16], _above: &[i16], _below: &[i16], _scratch_space: &mut [i16],
    _top: &mut [i16], _bottom: &mut [i16],
) {
}

pub fn generic_sampler() -> UpSampler {
    scalar::upsample_generic
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `h2v1_fancy_upsample`, `h1v2_fancy_upsample` and `h2v2_fancy_upsample` of
    /// libjpeg-turbo, one sample at a time.
    fn reference(input: &[i32], further: &[i32], x: usize, top: bool, h: bool, v: bool) -> i32 {
        let sum = |x: usize| if v { 3 * input[x] + further[x] } else { input[x] };
        if !h {
            return (sum(x) + if top { 1 } else { 2 }) >> 2;
        }
        let near = x / 2;
        let other = if x % 2 == 0 { near.checked_sub(1) } else { Some(near + 1) };
        let other = other.filter(|x| *x < input.len()).unwrap_or(near);
        let total = 3 * sum(near) + sum(other);
        match (v, x % 2) {
            (true, 0) => (total + 8) >> 4,
            (true, _) => (total + 7) >> 4,
            (false, 0) => (total + 1) >> 2,
            (false, _) => (total + 2) >> 2
        }
    }

    #[test]
    fn samplers_match_libjpeg_for_all_widths() {
        let options = DecoderOptions::default();
        let value = |seed: usize| ((seed * 7919 + seed * seed * 31) % 256) as i16;
        for width in 3..70 {
            let rows: Vec<Vec<i16>> =
                (0..3).map(|row| (0..width).map(|x| value(x + row * 100)).collect()).collect();
            let wide: Vec<Vec<i32>> =
                rows.iter().map(|row| row.iter().map(|x| i32::from(*x)).collect()).collect();
            for (sampler, h, v) in [
                (choose_horizontal_samp_function(&options), true, false),
                (choose_v_samp_function(&options), false, true),
                (choose_hv_samp_function(&options), true, true)
            ] {
                let out_width = width * (1 + usize::from(h));
                let mut scratch = vec![0; width];
                let mut top = vec![0; out_width];
                let mut bottom = vec![0; if v { out_width } else { 0 }];
                sampler(&rows[1], &rows[0], &rows[2], &mut scratch, &mut top, &mut bottom);
                for (output, further, is_top) in [(&top, 0, true), (&bottom, 2, false)] {
                    for (x, sample) in output.iter().enumerate() {
                        let expected = reference(&wide[1], &wide[further], x, is_top, h, v);
                        assert_eq!(i32::from(*sample), expected, "width {width}, {h} {v}, {x}");
                    }
                }
            }
        }
    }

    #[test]
    fn one_or_two_samples_are_repeated() {
        let options = DecoderOptions::default();
        let mut scratch = [0; 2];
        let (mut top, mut bottom) = ([0; 4], [0; 4]);
        choose_hv_samp_function(&options)(
            &[10, 200], &[0, 0], &[255, 255], &mut scratch, &mut top, &mut bottom,
        );
        assert_eq!((top, bottom), ([10, 10, 200, 200], [10, 10, 200, 200]));
        choose_horizontal_samp_function(&options)(
            &[10], &[], &[], &mut [], &mut top[..2], &mut [],
        );
        assert_eq!(top[..2], [10, 10]);
    }
}
