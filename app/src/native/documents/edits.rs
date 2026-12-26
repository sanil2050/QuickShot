//! Edit only verified, retained QuickShot paths on an unsaved Paint canvas.
use super::*;

pub(super) fn circle((cx, cy): Point, r: i32) -> Vec<Point> {
    (0..=72)
        .map(|i| {
            let t = i as f64 * std::f64::consts::TAU / 72.;
            (
                cx + (t.cos() * r as f64).round() as i32,
                cy + (t.sin() * r as f64).round() as i32,
            )
        })
        .collect()
}

pub(super) fn snapshot(win: &WindowIdentity) -> Result<LastPaintSquare, String> {
    last_paint_square()
        .lock()
        .map_err(|_| "Lost Paint session")?
        .clone()
        .filter(|s| s.window_id == win.window_id)
        .ok_or("No verified drawing in this Paint window".into())
}

fn bounds(p: &[Point]) -> (i32, i32, i32, i32) {
    let (x, y) = p[0];
    p.iter().fold((x, y, x, y), |(l, t, r, b), &(u, v)| {
        (l.min(u), t.min(v), r.max(u), b.max(v))
    })
}

pub(crate) fn inventory(win: &WindowIdentity) -> String {
    let Ok(s) = snapshot(win) else {
        return String::new();
    };
    let (x, y, side) = s.square;
    let mut text=String::from("\nRecorded Paint paths [id, left, top, right, bottom, point count] relative to drawing square 0..1000. Recheck before editing.");
    for (i, path) in s.strokes.iter().enumerate() {
        if let Some(label)=s.labels.get(i).filter(|s|!s.is_empty()){text.push_str(&format!(" component={label}"));}
        let (l, t, r, b) = bounds(path);
        text.push_str(&format!(
            " [{},{},{},{},{},{}]",
            i + 1,
            (l - x) * 1000 / side,
            (t - y) * 1000 / side,
            (r - x) * 1000 / side,
            (b - y) * 1000 / side,
            path.len()
        ));
    }
    text
}

pub(crate) fn named_ids(win:&WindowIdentity,name:&str)->Result<Vec<usize>,String>{
    let s=snapshot(win)?;
    let singular=name.strip_suffix('s').unwrap_or(name);
    let ids=s.labels.iter().enumerate().filter_map(|(i,label)|{
        let l=label.to_ascii_lowercase();
        let side=l.strip_prefix("left ").or_else(||l.strip_prefix("right "));
        (l==name || name!=singular && (l==singular ||side==Some(singular))).then_some(i+1)
    }).collect::<Vec<_>>();
    if ids.is_empty()||ids.len()>16{return Err("No unambiguous named Paint component. Inspect recorded paths.".into())}
    Ok(ids)
}

fn resolve(s: &LastPaintSquare, ids: &[usize]) -> Result<Vec<usize>, String> {
    if !ids.is_empty() {
        let mut list = ids.to_vec();
        list.sort_unstable();
        list.dedup();
        if list.len() != ids.len()
            || ids.len() > 6
            || ids.iter().any(|id| *id == 0 || *id > s.strokes.len())
        {
            return Err("Specify unique recorded Paint stroke IDs".into());
        }
        return Ok(list.into_iter().map(|i| i - 1).collect());
    }
    // For the wheel correction require two similar, closed bottom outlines.
    let (x, y, side) = s.square;
    let pair = s
        .strokes
        .iter()
        .enumerate()
        .filter_map(|(i, path)| {
            let (l, t, r, b) = bounds(path);
            let (w, h) = (r - l, b - t);
            (path.len() >= 5
                && path.first() == path.last()
                && (t + b) / 2 > y + side / 2
                && w >= 16
                && h >= 16
                && w.max(h) < side / 2
                && w.max(h) * 2 <= w.min(h) * 3)
                .then_some((i, (l + r) / 2, (t + b) / 2, w, h))
        })
        .collect::<Vec<_>>();
    if let [a, b] = pair.as_slice() {
        if a.1.min(b.1) < x + side / 2
            && a.1.max(b.1) > x + side / 2
            && (a.2 - b.2).abs() < side / 16
            && (a.3 - b.3).abs() < side / 16
            && (a.4 - b.4).abs() < side / 16
        {
            return Ok(vec![a.0, b.0]);
        }
    }
    Err(
        "Cannot uniquely identify two independent wheel outlines. Inspect the recorded paths."
            .into(),
    )
}

fn replacement(path: &[Point], kind: &str) -> Result<Option<Vec<Point>>, String> {
    let (l, t, r, b) = bounds(path);
    let radius = (r - l).min(b - t) / 2;
    match kind {
        "erase" => Ok(None),
        "grow"|"shrink"=>{
            let factor=if kind=="grow"{125}else{80};
            let (cx,cy)=((l+r)/2,(t+b)/2);
            Ok(Some(path.iter().map(|(x,y)|(cx+(x-cx)*factor/100,cy+(y-cy)*factor/100)).collect()))
        },
        "circle" if radius >= 8 => Ok(Some(circle(((l + r) / 2, (t + b) / 2), radius))),
        "rectangle" if radius >= 8 => Ok(Some(vec![(l, t), (r, t), (r, b), (l, b), (l, t)])),
        _ => Err("Choose erase, circle, or rectangle on a large enough outline".into()),
    }
}

// Use a conservative exclusion zone around the complete target, not just
// its endpoints. Never erase through an adjacent or intersecting path.
fn plan(
    s: &LastPaintSquare,
    ids: &[usize],
    kind: &str,
) -> Result<(Vec<usize>, Vec<Vec<Point>>), String> {
    let selected = resolve(s, ids)?;
    let mut new = Vec::new();
    for &id in &selected {
        let p = &s.strokes[id];
        let (mut l,mut t,mut r,mut b)=bounds(p);
        let label=s.labels.get(id).filter(|v|!v.is_empty());
        let updated=if matches!(kind,"grow"|"shrink") && label.is_some(){
            // All strokes belonging to one part transform around the same centre.
            let points=selected.iter().filter(|&&i|s.labels.get(i)==label)
                .flat_map(|&i|s.strokes[i].iter().copied()).collect::<Vec<_>>();
            let (a,c,d,e)=bounds(&points);
            let (cx,cy)=((a+d)/2,(c+e)/2);
            let factor=if kind=="grow"{125}else{80};
            Some(p.iter().map(|(x,y)|(cx+(x-cx)*factor/100,cy+(y-cy)*factor/100)).collect())
        }else{replacement(p,kind)?};
        if let Some(next)=updated{
            let (a,c,d,e)=bounds(&next);
            l=l.min(a);t=t.min(c);r=r.max(d);b=b.max(e);
            let (x,y,size)=s.square;
            if l<x||t<y||r>x+size||b>y+size{return Err("Edited path would leave the verified drawing area".into())}
            new.push(next);
        }
        for (i, other) in s.strokes.iter().enumerate() {
            if selected.contains(&i) {
                continue;
            }
            if other.windows(2).any(|seg| {
                let (a, c, d, e) = bounds(seg);
                d >= l - 12 && a <= r + 12 && e >= t - 12 && c <= b + 12
            }) {
                return Err("Another recorded stroke is too close to erase safely.".into());
            }
        }

    }
    if kind=="grow"{
        for (i,a) in new.iter().enumerate(){
            let (l,t,r,b)=bounds(a);
            if new.iter().enumerate().skip(i+1).any(|(j,p)|{
                if s.labels.get(selected[i]).is_some_and(|v|!v.is_empty() && Some(v)==s.labels.get(selected[j])){return false}
                let (x,y,u,v)=bounds(p);u>=l-3&&x<=r+3&&y<=b+3&&v>=t-3}){
                return Err("Enlarged components would overlap".into())
            }
        }
    }
    Ok((selected, new))
}

pub(crate) fn preview(win: &WindowIdentity, ids: &[usize], kind: &str) -> Result<String, String> {
    let s = snapshot(win)?;
    let (indices, _) = plan(&s, ids, kind)?;
    let names = indices
        .iter()
        .map(|i| (i + 1).to_string())
        .collect::<Vec<_>>()
        .join(", ");
    if matches!(kind,"grow"|"shrink"){
        let mut seen = Vec::<String>::new();
        for i in &indices {
            if let Some(label) = s.labels.get(*i).filter(|l| !l.is_empty()) {
                if !seen.iter().any(|existing| existing == label) {
                    seen.push(label.clone());
                }
            }
        }
        return Ok(format!("{} {} by erasing and redrawing those strokes? Use the small default eraser.",if kind=="grow"{"Enlarge"}else{"Shrink"},seen.join(", ")));
    }
    let change = if kind == "erase" {
        String::new()
    } else {
        format!(" and redraw as {kind} outlines")
    };
    let target = if ids.is_empty() {
        "wheel outlines"
    } else {
        "recorded strokes"
    };
    Ok(format!("Erase {target} {names}{change}? Use the small default Paint eraser. Other strokes will be checked."))
}

fn untouched(c: RECT, zones: &[(i32, i32, i32, i32)], erased: bool) -> Result<u64, String> {
    use std::hash::{DefaultHasher, Hasher};
    crate::capture::with_desktop_pixels(|pixels, w, h| {
        let (ox, oy) = crate::protocol::desktop_origin();
        let mut hash = DefaultHasher::new();
        for y in (c.top + 6).max(oy)..(c.bottom - 6).min(oy + h as i32) {
            for x in (c.left + 6).max(ox)..(c.right - 6).min(ox + w as i32) {
                let idx = ((y - oy) as usize * w + (x - ox) as usize) * 4;
                let p = &pixels[idx..idx + 3];
                if p.iter().all(|v| *v >= 248) {
                    continue;
                }
                if zones
                    .iter()
                    .any(|&(l, t, r, b)| x >= l - 3 && x <= r + 3 && y >= t - 3 && y <= b + 3)
                {
                    if erased {
                        return Err("Paint did not fully erase the selected strokes. Inspect before retrying.".into());
                    }
                } else {
                    hash.write_i32(x);
                    hash.write_i32(y);
                    hash.write(p);
                }
            }
        }
        Ok(hash.finish())
    })
}

pub(crate) fn edit(
    win: &WindowIdentity,
    ids: &[usize],
    kind: &str,
    guard: &InputGuard,
    speed: SpeedMode,
    overlay: &OverlayHandle,
) -> Outcome {
    let s = snapshot(win)?;
    let (selected, new) = plan(&s, ids, kind)?;
    let zones = selected
        .iter()
        .map(|i| bounds(&s.strokes[*i])).chain(new.iter().map(|p|bounds(p)))
        .collect::<Vec<_>>();
    let (sw, sh) = unsafe {
        (
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    let check = |eraser| {
        if guard.stopped() {
            return Err("Paint edit cancelled".to_string());
        }
        let current = verify_window_id_foreground(&win.window_id)?;
        if current.title != win.title || !is_continuable_untitled_paint_title(&current.title) {
            return Err("Paint document changed".into());
        }
        let (tool, c) = a11y::paint_tool(win.hwnd, eraser)?;
        if c != s.bounds {
            return Err("Paint canvas moved".into());
        }
        Ok(center(tool))
    };
    let park =
        |pt| executor::glide_mouse_to(pt, speed, overlay, guard, sw, sh).map_err(|e| e.message);
    let choose = |eraser| {
        let pt = check(eraser)?;
        park(pt)?;
        if check(eraser)? != pt {
            return Err("Paint ribbon moved".to_string());
        }
        executor::checked_down(win.hwnd, pt, guard, MOUSEEVENTF_LEFTDOWN)?.finish()?;
        thread::sleep(Duration::from_millis(120));
        Ok(pt)
    };
    check_existing_paint(win, true)?;
    let before = untouched(s.bounds, &zones, false)?;
    let pencil = check(false)?;
    choose(true)?;
    canvas_square_unobstructed(&win.window_id, win.hwnd, s.bounds, false)?;
    let mut at = None;
    for &id in &selected {
        if guard.stopped() || verify_window_id_foreground(&win.window_id)?.title!=win.title ||
            a11y::selected_paint_tool(win.hwnd,true)?.1!=s.bounds{return Err("Paint eraser target changed".into())}
        let t = executor::drag_path(win, &s.strokes[id], guard, speed, overlay, sw, sh, None)?;
        at.get_or_insert(t);
    }
    park(pencil)?;
    thread::sleep(Duration::from_millis(130));
    check(false)?;
    if before != untouched(s.bounds, &zones, true)? {
        return Err("Nearby Paint content changed. Stopped before redrawing.".into());
    }
    choose(false)?;
    for path in &new {
        if guard.stopped() || verify_window_id_foreground(&win.window_id)?.title!=win.title ||
            a11y::selected_paint_tool(win.hwnd,false)?.1!=s.bounds{return Err("Paint pencil target changed".into())}
        executor::drag_path(win, path, guard, speed, overlay, sw, sh, None)?;
    }
    park(pencil)?;
    thread::sleep(Duration::from_millis(130));
    check(false)?;
    if before != untouched(s.bounds, &zones, false)? {
        return Err("Paint content outside the edit changed".into());
    }
    if !new.is_empty() {
        verify_ink(&new)?;
    }
    let mut retained = s
        .strokes
        .into_iter()
        .enumerate()
        .filter_map(|(i, p)| (!selected.contains(&i)).then_some(p))
        .collect::<Vec<_>>();
    let mut labels=s.labels.iter().enumerate().filter(|(i,_)|!selected.contains(i)).map(|(_,s)|s.clone()).collect::<Vec<_>>();
    if !new.is_empty(){labels.extend(selected.iter().map(|&i|s.labels.get(i).cloned().unwrap_or_default()));}
    retained.extend(new);
    if retained.is_empty() {
        blank_square(s.bounds)?;
        *last_paint_square()
            .lock()
            .map_err(|_| "Lost Paint history")? = None;
    } else {
        store_last_paint_square(&win.window_id, s.bounds, s.square, retained,labels)?;
    }
    let current = verify_window_id_foreground(&win.window_id)?;
    let effect = if kind == "erase" {
        "erased".to_string()
    } else {
        format!("replaced with {kind} outlines")
    };
    Ok((
        format!(
            "Verified {} Paint strokes {effect}. Other ink unchanged.",
            selected.len()
        ),
        current,
        at.ok_or("No eraser stroke")?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wheel_edit_is_local_and_requires_unambiguous_paths() {
        let mut s = LastPaintSquare {
            window_id: String::new(),
            bounds: RECT::default(),
            square: (0, 0, 1000),
            ink: 0,
            labels:vec![],
            strokes: paths("car", "").unwrap(),
        };
        let (ids, replacements) = plan(&s, &[], "circle").unwrap();
        assert_eq!(ids, [3, 4]);
        for (path, i) in replacements.iter().zip(ids) {
            assert_eq!(path.len(), 73);
            assert_eq!(bounds(path), bounds(&s.strokes[i]));
        }
        assert!(plan(&s, &[0], "erase").is_err());
        assert!(plan(&s, &[4, 4], "erase").is_err());
        assert!(plan(&s, &[4], "erase").is_ok());
        s.strokes.push(vec![(200, 680), (300, 680)]);
        assert!(plan(&s, &[], "circle").is_err());
        s.strokes.pop();
        s.strokes.pop();
        assert!(plan(&s, &[], "circle").is_err());
    }
}
