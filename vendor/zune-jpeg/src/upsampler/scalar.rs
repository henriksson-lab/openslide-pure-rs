/*
 * Copyright (c) 2023.
 *
 * This software is free software;
 *
 * You can redistribute it or modify it under terms of the MIT, Apache License or Zlib license
 */

//! The filters give the same samples as the "fancy" upsampling of libjpeg-turbo,
//! whose rounding alternates between neighbouring samples.
//!
//! The functions are inlined in callers that are compiled for other targets, so
//! the loops are written for the compiler to vectorize.

/// Make rows of twice the width, from sums with a weight of `1 << (SHIFT - 2)`.
///
/// Each sample is 3/4 of the nearer input and 1/4 of the further one. The first
/// and the last have no further input.
#[inline(always)]
fn double_width<const SHIFT: i16>(
    input: &[i16], output: &mut [i16], round_left: i16, round_right: i16,
) {
    let n = input.len();
    assert_eq!(n * 2, output.len());
    let (Some(&first), Some(&last)) = (input.first(), input.last()) else {
        return;
    };
    output[0] = (4 * first + round_left) >> SHIFT;
    output[2 * n - 1] = (4 * last + round_right) >> SHIFT;
    if n == 1 {
        return;
    }
    output[1] = (3 * first + input[1] + round_right) >> SHIFT;
    output[2 * n - 2] = (3 * last + input[n - 2] + round_left) >> SHIFT;

    let pairs = output[2..2 * n - 2].chunks_exact_mut(2);
    for (((pair, near), left), right) in
        pairs.zip(&input[1..n - 1]).zip(&input[..n - 2]).zip(&input[2..])
    {
        let near = 3 * near;
        pair[0] = (near + left + round_left) >> SHIFT;
        pair[1] = (near + right + round_right) >> SHIFT;
    }
}

/// Libjpeg only interpolates horizontally if there are more than two samples.
#[inline(always)]
fn repeat_horizontal(input: &[i16], output: &mut [i16]) {
    for (pair, sample) in output.chunks_exact_mut(2).zip(input) {
        pair.fill(*sample);
    }
}

#[inline(always)]
pub fn upsample_horizontal(
    input: &[i16], _above: &[i16], _below: &[i16], _scratch: &mut [i16], output: &mut [i16],
    _bottom: &mut [i16],
) {
    if input.len() > 2 {
        double_width::<2>(input, output, 1, 2);
    } else {
        repeat_horizontal(input, output);
    }
}

#[inline(always)]
pub fn upsample_vertical(
    input: &[i16], above: &[i16], below: &[i16], _scratch: &mut [i16], top: &mut [i16],
    bottom: &mut [i16],
) {
    for (output, further, round) in [(top, above, 1), (bottom, below, 2)] {
        for ((output, near), further) in output.iter_mut().zip(input).zip(further) {
            *output = (3 * near + further + round) >> 2;
        }
    }
}

#[inline(always)]
pub fn upsample_hv(
    input: &[i16], above: &[i16], below: &[i16], scratch: &mut [i16], top: &mut [i16],
    bottom: &mut [i16],
) {
    let sums = &mut scratch[..input.len()];
    for (output, further) in [(top, above), (bottom, below)] {
        if input.len() <= 2 {
            repeat_horizontal(input, output);
            continue;
        }
        for ((sum, near), further) in sums.iter_mut().zip(input).zip(further) {
            *sum = 3 * near + further;
        }
        double_width::<4>(sums, output, 8, 7);
    }
}

pub fn upsample_generic(
    input: &[i16], _above: &[i16], _below: &[i16], _scratch: &mut [i16], output: &mut [i16],
    _bottom: &mut [i16],
) {
    // use nearest sample
    let difference = output.len() / input.len();
    if difference > 0 {
        // nearest neighbour
        for (input, chunk_output) in input.iter().zip(output.chunks_exact_mut(difference)) {
            for x in chunk_output.iter_mut() {
                *x = *input;
            }
        }
    }
}
