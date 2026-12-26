//! 日本語フォントの行の寸法を直す

/// 行の中央に文字が来るよう、フォントの寸法を書き換える。
///
/// 游ゴシックなどは行間（lineGap）が大きい。egui は行間をすべて文字の下に足すので、そのままだと文字が上に寄る。
/// 漢字の中央（ベースラインから 0.37 em 上）を挟んで上下を同じ高さにし、行間は 0 にする。
/// 読めない形式なら何もしない
pub fn center_lines(font: &mut [u8]) {
    let _ = patch(font);
}

fn patch(b: &mut [u8]) -> Option<()> {
    const ASCENT: f32 = 1.06;
    const DESCENT: f32 = -0.32;
    let base = if b.get(..4)? == b"ttcf" {
        u32_at(b, 12)? as usize
    } else {
        0
    };
    let count = u16_at(b, base + 4)? as usize;
    let table = |b: &[u8], tag: &[u8; 4]| {
        (0..count)
            .map(|i| base + 12 + i * 16)
            .find(|r| b.get(*r..*r + 4) == Some(tag))
            .and_then(|r| u32_at(b, r + 8))
    };
    let upem = f32::from(u16_at(b, table(b, b"head")? as usize + 18)?);
    let values = [(ASCENT * upem) as i16, (DESCENT * upem) as i16, 0];
    // hhea: ascender, descender, lineGap / OS/2: sTypoAscender, sTypoDescender, sTypoLineGap
    let hhea = table(b, b"hhea")? as usize + 4;
    let os2 = table(b, b"OS/2").map(|o| o as usize + 68);
    for at in [Some(hhea), os2].into_iter().flatten() {
        for (i, v) in values.iter().enumerate() {
            b.get_mut(at + i * 2..at + i * 2 + 2)?
                .copy_from_slice(&v.to_be_bytes());
        }
    }
    Some(())
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 表が 3 つだけの小さなフォントを、単体と TTC の両方で試す
    #[test]
    fn 行間をなくして上下をそろえる() {
        for ttc in [false, true] {
            let base = if ttc { 16 } else { 0 };
            let mut b = vec![0u8; 400];
            if ttc {
                b[..4].copy_from_slice(b"ttcf");
                b[12..16].copy_from_slice(&(base as u32).to_be_bytes());
            }
            b[base + 5] = 3;
            for (i, (tag, at)) in [(b"head", 100u32), (b"hhea", 200), (b"OS/2", 260)]
                .into_iter()
                .enumerate()
            {
                let r = base + 12 + i * 16;
                b[r..r + 4].copy_from_slice(tag);
                b[r + 8..r + 12].copy_from_slice(&at.to_be_bytes());
            }
            b[118..120].copy_from_slice(&2048u16.to_be_bytes());
            b[208..210].copy_from_slice(&1000u16.to_be_bytes());
            center_lines(&mut b);
            let v = |at: usize| u16_at(&b, at).unwrap() as i16;
            assert_eq!([v(204), v(206), v(208)], [2170, -655, 0]);
            assert_eq!([v(328), v(330), v(332)], [2170, -655, 0]);
        }
        center_lines(&mut [1, 2, 3]);
    }
}
