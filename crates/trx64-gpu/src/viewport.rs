//! Where the picture goes inside the window: pure arithmetic, no GPU.
//!
//! The GPU path letterboxes instead of snapping the window to the canvas ratio (the soft
//! path's `aspect_snap`), so any window size shows an undistorted picture with black bars.

/// How the picture is scaled to the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scale {
    /// The largest whole multiple of the canvas height that fits (crisp, may leave bars
    /// on all sides). Falls back to `Fit` when even 1× does not fit.
    Integer,
    /// As large as fits while keeping the aspect ratio.
    Fit,
}

/// A rectangle in surface pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Place a `src_w×src_h` canvas, whose pixels are `par` times as wide as they are tall
/// (1.0 = square), centred in a `surf_w×surf_h` surface.
pub fn place(surf_w: u32, surf_h: u32, src_w: u32, src_h: u32, par: f64, scale: Scale) -> Rect {
    if surf_w == 0 || surf_h == 0 || src_w == 0 || src_h == 0 {
        return Rect { x: 0, y: 0, w: surf_w, h: surf_h };
    }
    let par = if par.is_finite() && par > 0.0 { par } else { 1.0 };
    let disp_w = src_w as f64 * par; // the canvas's width in "height pixels"
    let (w, h) = match scale {
        Scale::Integer => {
            // Whole multiples of the canvas HEIGHT keep scanlines even; the width follows
            // the aspect ratio. The largest multiple whose width also fits.
            let mut k = surf_h / src_h;
            while k > 0 && (disp_w * k as f64).round() as u32 > surf_w {
                k -= 1;
            }
            if k == 0 {
                return place(surf_w, surf_h, src_w, src_h, par, Scale::Fit);
            }
            ((disp_w * k as f64).round() as u32, src_h * k)
        }
        Scale::Fit => {
            let s = (surf_w as f64 / disp_w).min(surf_h as f64 / src_h as f64);
            let w = ((disp_w * s).round() as u32).clamp(1, surf_w);
            let h = ((src_h as f64 * s).round() as u32).clamp(1, surf_h);
            (w, h)
        }
    };
    Rect { x: (surf_w - w) / 2, y: (surf_h - h) / 2, w, h }
}

/// Pixel aspect ratio of the C64's VIC-II output on a 4:3 display (pixel width ÷ height):
/// PAL ≈ 0.9365 (7.881984 MHz dot clock), NTSC 0.75 (8.181816 MHz). The values Denise and
/// VICE use for "true aspect".
pub fn c64_par(ntsc: bool) -> f64 {
    if ntsc {
        0.75
    } else {
        0.936_48
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_scale_takes_the_largest_whole_multiple_and_centres_it() {
        // 1920×1080 with the PAL canvas 384×272, square pixels: 3× = 1152×816.
        let r = place(1920, 1080, 384, 272, 1.0, Scale::Integer);
        assert_eq!(r, Rect { x: 384, y: 132, w: 1152, h: 816 });
        // 3840×2160: 7× = 2688×1904.
        let r = place(3840, 2160, 384, 272, 1.0, Scale::Integer);
        assert_eq!((r.w, r.h), (2688, 1904));
    }

    #[test]
    fn integer_scale_is_limited_by_width_too() {
        // Tall narrow window: height would allow 4×, width only 2×.
        let r = place(800, 1200, 384, 272, 1.0, Scale::Integer);
        assert_eq!((r.w, r.h), (768, 544));
    }

    #[test]
    fn integer_scale_below_one_falls_back_to_fit() {
        let r = place(200, 100, 384, 272, 1.0, Scale::Integer);
        assert!(r.w <= 200 && r.h <= 100 && r.w > 0 && r.h > 0);
    }

    #[test]
    fn fit_keeps_the_aspect_ratio() {
        let r = place(1920, 1080, 384, 272, 1.0, Scale::Fit);
        assert_eq!(r.h, 1080);
        assert_eq!(r.w, (384.0 * 1080.0 / 272.0_f64).round() as u32); // 1525
        assert_eq!(r.x, (1920 - r.w) / 2);
    }

    #[test]
    fn pixel_aspect_narrows_the_picture() {
        let sq = place(1920, 1080, 384, 272, 1.0, Scale::Fit);
        let pal = place(1920, 1080, 384, 272, c64_par(false), Scale::Fit);
        assert_eq!(pal.h, sq.h);
        assert!(pal.w < sq.w);
        let ntsc = place(1920, 1080, 384, 247, c64_par(true), Scale::Integer);
        // 4× height (988 ≤ 1080), width 384·0.75·4 = 1152.
        assert_eq!((ntsc.w, ntsc.h), (1152, 988));
    }

    #[test]
    fn degenerate_sizes_do_not_panic() {
        assert_eq!(place(0, 0, 384, 272, 1.0, Scale::Fit), Rect { x: 0, y: 0, w: 0, h: 0 });
        let r = place(10, 10, 0, 0, 1.0, Scale::Integer);
        assert_eq!((r.w, r.h), (10, 10));
    }
}
