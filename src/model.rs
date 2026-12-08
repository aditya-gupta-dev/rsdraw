//! Scene edits and history are independent of GTK event delivery.
//!
//! Elements are reference counted and copy-on-write: undo snapshots, the
//! clipboard, drags and the renderer's cache share unchanged elements instead
//! of deep-copying the whole scene for every edit.
use crate::{canvas::*, config::Config, keys::Action};
use std::{
    collections::BTreeSet,
    rc::Rc,
    time::{Duration, Instant},
};

const HISTORY_LIMIT: usize = 100;
/// Slider changes closer together than this form one undo step.
const LIVE_EDIT_WINDOW: Duration = Duration::from_millis(700);
/// Excalidraw's MIN_ZOOM, MAX_ZOOM and ZOOM_STEP.
pub const MIN_ZOOM: f64 = 0.1;
pub const MAX_ZOOM: f64 = 30.;
pub const ZOOM_STEP: f64 = 0.1;
pub type Elements = Vec<Rc<Element>>;

/// Excalidraw's getNormalizedZoom: rounded to 6 decimals and clamped.
pub fn normalized_zoom(zoom: f64) -> f64 {
    ((zoom * 1e6).round() / 1e6).clamp(MIN_ZOOM, MAX_ZOOM)
}
/// Element-wise identity, falling back to value equality.
pub fn same_elements(a: &[Rc<Element>], b: &[Rc<Element>]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| Rc::ptr_eq(x, y) || x == y)
}

#[derive(Clone)]
pub enum Drag {
    Draw {
        origin: Point,
    },
    Move {
        origin: Point,
        before: Elements,
        originals: Elements,
    },
    Resize {
        bounds: Bounds,
        before: Elements,
        originals: Elements,
    },
    Marquee {
        origin: Point,
        end: Point,
        previous: BTreeSet<usize>,
    },
    Erase {
        before: Elements,
        last: Point,
    },
    Pan {
        origin: Point,
        pan: Point,
    },
}

pub struct Scene {
    pub elements: Elements,
    pub selected: BTreeSet<usize>,
    pub preview: Option<Element>,
    pub editing: Option<Element>,
    pub edit_index: Option<usize>,
    pub drag: Option<Drag>,
    pub tool: Tool,
    pub tool_lock: bool,
    pub style: Style,
    /// Render-time color transform, as Excalidraw's appState.theme.
    pub theme: Theme,
    pub pan: Point,
    pub zoom: f64,
    pub space_down: bool,
    pub clipboard: Elements,
    undo: Vec<Elements>,
    redo: Vec<Elements>,
    /// Counts history changes, so a live edit can tell nothing else happened.
    history_generation: u64,
    /// The last live (slider) edit: its control, time, and history generation.
    live_edit: Option<(&'static str, Instant, u64)>,
}
impl Scene {
    pub fn new(config: &Config) -> Self {
        let d = &config.drawing;
        Self {
            elements: vec![],
            selected: BTreeSet::new(),
            preview: None,
            editing: None,
            edit_index: None,
            drag: None,
            tool: Tool::Freehand,
            tool_lock: d.tool_lock,
            style: Style {
                color: parse_color(&d.default_color).unwrap(),
                width: d.default_width,
                roughness: d.roughness,
                fill: parse_color(&d.fill_color).unwrap(),
                fill_style: d.fill_style,
                stroke_style: d.stroke_style,
                font: d.font_family.clone(),
                font_size: d.font_size,
                rounded: d.rounded,
                stroke_variability: d.stroke_variability,
            },
            theme: d.theme,
            pan: (0., 0.),
            zoom: 1.,
            space_down: false,
            clipboard: vec![],
            undo: vec![],
            redo: vec![],
            history_generation: 0,
            live_edit: None,
        }
    }
    pub fn world(&self, p: Point) -> Point {
        (
            (p.0 - self.pan.0) / self.zoom,
            (p.1 - self.pan.1) / self.zoom,
        )
    }
    pub fn screen(&self, p: Point) -> Point {
        (p.0 * self.zoom + self.pan.0, p.1 * self.zoom + self.pan.1)
    }
    fn record(&mut self, before: Elements) {
        if same_elements(&before, &self.elements) {
            return;
        }
        if self.undo.len() == HISTORY_LIMIT {
            self.undo.remove(0);
        }
        self.undo.push(before);
        self.redo.clear();
        self.history_generation += 1;
    }
    pub fn undo(&mut self) {
        self.cancel_drag();
        if let Some(before) = self.undo.pop() {
            self.redo
                .push(std::mem::replace(&mut self.elements, before));
            self.selected.clear();
            self.history_generation += 1;
        }
    }
    pub fn redo(&mut self) {
        self.cancel_drag();
        if let Some(after) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.elements, after));
            self.selected.clear();
            self.history_generation += 1;
        }
    }
    pub fn selection_bounds(&self) -> Option<Bounds> {
        self.selected
            .iter()
            .filter_map(|&i| self.elements.get(i))
            .map(|e| e.bounds())
            .reduce(Bounds::union)
    }
    /// Excalidraw's bottom-right ("se") transform handle: 8 px square,
    /// 2 px outside the selection border's corner.
    pub fn resize_handle(&self) -> Option<Bounds> {
        let b = self.selection_bounds()?;
        let z = self.zoom;
        Some(Bounds {
            x: b.x + b.w + 2. / z,
            y: b.y + b.h + 2. / z,
            w: 8. / z,
            h: 8. / z,
        })
    }
    pub fn hit(&self, p: Point) -> Option<usize> {
        self.elements.iter().rposition(|e| e.hit(p, 6. / self.zoom))
    }
    pub fn set_tool(&mut self, tool: Tool) {
        self.cancel_drag();
        self.commit_text();
        self.tool = tool;
        self.selected.clear();
    }
    pub fn begin_text(&mut self, pos: Point, index: Option<usize>) {
        self.commit_text();
        self.edit_index = index;
        self.editing = Some(
            index
                .and_then(|i| self.elements.get(i))
                .map(|e| e.as_ref().clone())
                .unwrap_or_else(|| {
                    Element::new(
                        Geometry::Text {
                            pos,
                            text: String::new(),
                        },
                        self.style.clone(),
                    )
                }),
        );
        self.selected.clear();
    }
    pub fn commit_text(&mut self) {
        if let Some(e) = self.editing.take() {
            let before = self.elements.clone();
            let nonempty = e.text().is_some_and(|text| !text.trim().is_empty());
            if let Some(i) = self.edit_index.take() {
                if nonempty {
                    if *self.elements[i] != e {
                        self.elements[i] = Rc::new(e);
                    }
                    self.selected = BTreeSet::from([i]);
                } else {
                    self.elements.remove(i);
                    self.selected.clear();
                }
            } else if nonempty {
                self.elements.push(Rc::new(e));
                self.selected = BTreeSet::from([self.elements.len() - 1]);
            }
            self.record(before);
            if !self.tool_lock {
                self.tool = Tool::Selection;
            }
        }
    }
    pub fn delete(&mut self) {
        let before = self.elements.clone();
        let selected = &self.selected;
        let mut index = 0;
        self.elements.retain(|_| {
            let keep = !selected.contains(&index);
            index += 1;
            keep
        });
        self.selected.clear();
        self.record(before);
    }
    pub fn clear(&mut self) {
        self.cancel_drag();
        self.editing = None;
        self.edit_index = None;
        let before = std::mem::take(&mut self.elements);
        self.selected.clear();
        self.record(before);
    }
    /// Duplicates the selection with new seeds (Excalidraw's Ctrl+D).
    pub fn duplicate(&mut self, offset: Point) {
        let before = self.elements.clone();
        let mut new = BTreeSet::new();
        for i in self.selected.clone() {
            let mut e = self.elements[i].duplicate();
            e.translate(offset.0, offset.1);
            new.insert(self.elements.len());
            self.elements.push(Rc::new(e));
        }
        self.selected = new;
        self.record(before);
    }
    pub fn copy(&mut self) {
        self.clipboard = self
            .selected
            .iter()
            .map(|&i| self.elements[i].clone())
            .collect();
    }
    pub fn paste(&mut self) {
        if self.clipboard.is_empty() {
            return;
        }
        let before = self.elements.clone();
        self.selected.clear();
        for e in &self.clipboard {
            let mut e = e.duplicate();
            e.translate(20., 20.);
            self.selected.insert(self.elements.len());
            self.elements.push(Rc::new(e));
        }
        self.record(before);
        self.tool = Tool::Selection;
    }
    pub fn nudge(&mut self, dx: f64, dy: f64) {
        let before = self.elements.clone();
        for &i in &self.selected {
            Rc::make_mut(&mut self.elements[i]).translate(dx, dy);
        }
        self.record(before);
    }
    /// The theme is applied when painting, so history needs no rewriting.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }
    pub fn restyle(&mut self, change: impl Fn(&mut Style)) {
        self.live_edit = None;
        self.apply_style(&change, true);
    }
    /// A restyle from a continuously dragged control such as an F1 slider.
    /// Successive changes from the same control become one undo step.
    pub fn restyle_live(&mut self, control: &'static str, change: impl Fn(&mut Style)) {
        let merge = self.live_edit.is_some_and(|(c, at, generation)| {
            c == control && at.elapsed() < LIVE_EDIT_WINDOW && generation == self.history_generation
        });
        let recorded = self.apply_style(&change, !merge);
        self.live_edit =
            (merge || recorded).then(|| (control, Instant::now(), self.history_generation));
    }
    /// Returns whether an undo step was recorded.
    fn apply_style(&mut self, change: &impl Fn(&mut Style), record: bool) -> bool {
        change(&mut self.style);
        if let Some(e) = &mut self.editing {
            e.set_style(change);
        }
        let before = self.elements.clone();
        for &i in &self.selected {
            let mut style = self.elements[i].style().clone();
            change(&mut style);
            if style != *self.elements[i].style() {
                Rc::make_mut(&mut self.elements[i]).set_style(change);
            }
        }
        let generation = self.history_generation;
        if record {
            self.record(before);
        }
        self.history_generation != generation
    }
    pub fn reorder(&mut self, action: Action) {
        if self.selected.is_empty() {
            return;
        }
        let before = self.elements.clone();
        let mut tagged: Vec<_> = self
            .elements
            .drain(..)
            .enumerate()
            .map(|(i, e)| (self.selected.contains(&i), e))
            .collect();
        match action {
            Action::BringFront => tagged.sort_by_key(|(s, _)| *s),
            Action::SendBack => tagged.sort_by_key(|(s, _)| !*s),
            Action::BringForward => {
                for i in (0..tagged.len().saturating_sub(1)).rev() {
                    if tagged[i].0 && !tagged[i + 1].0 {
                        tagged.swap(i, i + 1);
                    }
                }
            }
            Action::SendBackward => {
                for i in 1..tagged.len() {
                    if tagged[i].0 && !tagged[i - 1].0 {
                        tagged.swap(i, i - 1);
                    }
                }
            }
            _ => {}
        }
        self.selected = tagged
            .iter()
            .enumerate()
            .filter_map(|(i, (s, _))| s.then_some(i))
            .collect();
        self.elements = tagged.into_iter().map(|(_, e)| e).collect();
        self.record(before);
    }
    /// Zooms to `zoom` (normalized) keeping the scene point under `screen`.
    pub fn zoom_to(&mut self, zoom: f64, screen: Point) {
        let world = self.world(screen);
        self.zoom = normalized_zoom(zoom);
        self.pan = (
            screen.0 - world.0 * self.zoom,
            screen.1 - world.1 * self.zoom,
        );
    }
    /// Excalidraw's wheel zoom (App.wheel.ts zoomBy); `delta_y` is in CSS
    /// pixels and positive zooms out.
    pub fn zoom_by_wheel(&mut self, delta_y: f64, screen: Point) {
        if delta_y == 0. {
            return;
        }
        let sign = delta_y.signum();
        let max_step = ZOOM_STEP * 100.;
        let abs = delta_y.abs();
        let delta = if abs > max_step {
            max_step * sign
        } else {
            delta_y
        };
        let mut zoom = self.zoom - delta / 100.;
        zoom += self.zoom.max(1.).log10() * -sign * (abs / 20.).min(1.);
        self.zoom_to(zoom, screen);
    }
    /// Excalidraw's zoom to fit: centers all elements, never zooming past 100%.
    pub fn zoom_fit(&mut self, w: f64, h: f64) {
        if let Some(b) = self
            .elements
            .iter()
            .map(|e| e.bounds())
            .reduce(Bounds::union)
        {
            self.zoom = normalized_zoom((w / b.w.max(1.)).min(h / b.h.max(1.)).min(1.));
            self.pan = (
                w / 2. - (b.x + b.w / 2.) * self.zoom,
                h / 2. - (b.y + b.h / 2.) * self.zoom,
            );
        }
    }
    pub fn pointer_down(&mut self, screen: Point, shift: bool, alt: bool, middle: bool) {
        self.commit_text();
        let p = self.world(screen);
        if middle || self.space_down || self.tool == Tool::Hand {
            self.drag = Some(Drag::Pan {
                origin: screen,
                pan: self.pan,
            });
            return;
        }
        match self.tool {
            Tool::Text => self.begin_text(p, None),
            Tool::Selection => {
                if let (Some(b), Some(handle)) = (self.selection_bounds(), self.resize_handle()) {
                    if handle.contains(p, 2. / self.zoom) {
                        self.drag = Some(Drag::Resize {
                            bounds: b,
                            before: self.elements.clone(),
                            originals: self.elements.clone(),
                        });
                        return;
                    }
                }
                if let Some(i) = self.hit(p) {
                    if shift {
                        if !self.selected.insert(i) {
                            self.selected.remove(&i);
                            return;
                        }
                    } else if !self.selected.contains(&i) {
                        self.selected = BTreeSet::from([i]);
                    }
                    let before = self.elements.clone();
                    if alt {
                        // Alt+drag leaves copies behind and moves the originals'
                        // duplicates, each with a new seed.
                        let copies: Vec<_> = self
                            .selected
                            .iter()
                            .map(|&i| Rc::new(self.elements[i].duplicate()))
                            .collect();
                        self.selected.clear();
                        for e in copies {
                            self.selected.insert(self.elements.len());
                            self.elements.push(e);
                        }
                    }
                    self.drag = Some(Drag::Move {
                        origin: p,
                        before,
                        originals: self.elements.clone(),
                    });
                } else {
                    if !shift {
                        self.selected.clear();
                    }
                    self.drag = Some(Drag::Marquee {
                        origin: p,
                        end: p,
                        previous: self.selected.clone(),
                    });
                }
            }
            Tool::Eraser => {
                self.selected.clear();
                self.drag = Some(Drag::Erase {
                    before: self.elements.clone(),
                    last: p,
                });
                self.erase_at(p);
            }
            tool => {
                self.selected.clear();
                let geometry = if tool == Tool::Freehand {
                    Geometry::stroke(&[p])
                } else {
                    Geometry::Shape {
                        tool,
                        start: p,
                        end: p,
                    }
                };
                self.preview = Some(Element::new(geometry, self.style.clone()));
                self.drag = Some(Drag::Draw { origin: p });
            }
        }
    }
    fn erase_at(&mut self, p: Point) {
        let zoom = self.zoom;
        self.elements.retain(|e| !e.hit(p, 10. / zoom));
    }
    pub fn pointer_move(&mut self, screen: Point, shift: bool, alt: bool) {
        let p = self.world(screen);
        if let Some(mut drag) = self.drag.take() {
            match &mut drag {
                Drag::Pan { origin, pan } => {
                    self.pan = (pan.0 + screen.0 - origin.0, pan.1 + screen.1 - origin.1)
                }
                Drag::Draw { origin } => {
                    let zoom = self.zoom;
                    if let Some(e) = &mut self.preview {
                        if let Some(last) = e.geometry().last_sample() {
                            if distance(last, p) >= 0.5 / zoom {
                                e.geometry_mut().push_sample(p);
                            }
                        } else if let Geometry::Shape { tool, .. } = *e.geometry() {
                            let shape = constrained_shape(tool, *origin, p, shift, alt);
                            if let Geometry::Shape { start, end, .. } = e.geometry_mut() {
                                (*start, *end) = shape;
                            }
                        }
                    }
                }
                Drag::Move {
                    origin, originals, ..
                } => {
                    let mut dx = p.0 - origin.0;
                    let mut dy = p.1 - origin.1;
                    if shift {
                        if dx.abs() > dy.abs() {
                            dy = 0.;
                        } else {
                            dx = 0.;
                        }
                    }
                    for &i in &self.selected {
                        let mut e = originals[i].as_ref().clone();
                        e.translate(dx, dy);
                        self.elements[i] = Rc::new(e);
                    }
                }
                Drag::Resize {
                    bounds, originals, ..
                } => {
                    let mut w = (p.0 - bounds.x).max(1.);
                    let mut h = (p.1 - bounds.y).max(1.);
                    if shift {
                        let scale = (w / bounds.w.max(1.)).max(h / bounds.h.max(1.));
                        w = bounds.w * scale;
                        h = bounds.h * scale;
                    }
                    let to = Bounds {
                        x: bounds.x,
                        y: bounds.y,
                        w,
                        h,
                    };
                    for &i in &self.selected {
                        let mut e = originals[i].as_ref().clone();
                        e.resize(*bounds, to);
                        self.elements[i] = Rc::new(e);
                    }
                }
                Drag::Marquee {
                    origin,
                    end,
                    previous,
                } => {
                    let b = Bounds::between(*origin, p);
                    self.selected = previous.clone();
                    for (i, e) in self.elements.iter().enumerate() {
                        if b.encloses(e.bounds()) {
                            self.selected.insert(i);
                        }
                    }
                    *end = p;
                }
                Drag::Erase { last, .. } => {
                    let steps = (distance(*last, p) / (5. / self.zoom))
                        .ceil()
                        .clamp(1., 2000.) as usize;
                    for i in 1..=steps {
                        let t = i as f64 / steps as f64;
                        self.erase_at((last.0 + (p.0 - last.0) * t, last.1 + (p.1 - last.1) * t));
                    }
                    *last = p;
                }
            }
            self.drag = Some(drag);
        }
    }
    pub fn pointer_up(&mut self, screen: Point, shift: bool, alt: bool) {
        self.pointer_move(screen, shift, alt);
        match self.drag.take() {
            Some(Drag::Draw { .. }) => {
                if let Some(e) = self.preview.take() {
                    let b = e.bounds();
                    if matches!(e.geometry(), Geometry::Stroke { .. }) || b.w > 2. || b.h > 2. {
                        let before = self.elements.clone();
                        self.elements.push(Rc::new(e));
                        self.record(before);
                        if !self.tool_lock && self.tool != Tool::Freehand {
                            self.tool = Tool::Selection;
                            self.selected = BTreeSet::from([self.elements.len() - 1]);
                        }
                    }
                }
            }
            Some(
                Drag::Move { before, .. }
                | Drag::Resize { before, .. }
                | Drag::Erase { before, .. },
            ) => self.record(before),
            _ => {}
        }
    }
    pub fn cancel_drag(&mut self) {
        if let Some(
            Drag::Move { before, .. } | Drag::Resize { before, .. } | Drag::Erase { before, .. },
        ) = self.drag.take()
        {
            self.elements = before;
            self.selected.clear();
        }
        self.preview = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scene() -> Scene {
        Scene::new(&Config::default())
    }
    fn rect(s: &mut Scene) {
        s.tool = Tool::Rectangle;
        s.pointer_down((10., 10.), false, false, false);
        s.pointer_up((110., 90.), false, false);
    }
    #[test]
    fn undo_redo_and_clear_are_transactions() {
        let mut s = scene();
        rect(&mut s);
        let e = s.elements.clone();
        s.clear();
        assert!(s.elements.is_empty());
        s.undo();
        assert_eq!(s.elements, e);
        s.undo();
        assert!(s.elements.is_empty());
        s.redo();
        assert_eq!(s.elements, e);
        s.undo();
        rect(&mut s);
        s.redo();
        assert_eq!(s.elements.len(), 1);
    }
    #[test]
    fn drag_cancel_restores_and_release_keeps_final_position() {
        let mut s = scene();
        rect(&mut s);
        s.set_tool(Tool::Selection);
        let original = s.elements.clone();
        s.pointer_down((10., 40.), false, false, false);
        s.pointer_move((60., 80.), false, false);
        assert_ne!(s.elements, original);
        s.cancel_drag();
        assert_eq!(s.elements, original);
        s.pointer_down((10., 40.), false, false, false);
        s.pointer_up((60., 80.), false, false);
        assert_eq!(s.elements[0].bounds().x, 60.);
        s.undo();
        assert_eq!(s.elements, original);
    }
    #[test]
    fn eraser_is_single_undo_even_across_fast_motion() {
        let mut s = scene();
        rect(&mut s);
        s.tool = Tool::Eraser;
        s.pointer_down((0., 40.), false, false, false);
        s.pointer_up((120., 40.), false, false);
        assert!(s.elements.is_empty());
        s.undo();
        assert_eq!(s.elements.len(), 1);
    }
    #[test]
    fn theme_changes_the_whole_scene_and_survives_undo() {
        let mut s = scene();
        rect(&mut s);
        rect(&mut s);
        let history = s.undo.clone();
        s.set_theme(Theme::Light);
        assert_eq!(s.theme, Theme::Light);
        s.undo();
        s.redo();
        assert_eq!(s.theme, Theme::Light);
        assert!(
            history
                .iter()
                .zip(&s.undo)
                .all(|(a, b)| a.iter().zip(b).all(|(x, y)| Rc::ptr_eq(x, y))),
            "a theme change must not copy history"
        );
    }
    #[test]
    fn zoom_preserves_pointer_world_position() {
        let mut s = scene();
        s.pan = (30., 40.);
        let p = (200., 300.);
        let world = s.world(p);
        s.zoom_to(2., p);
        assert_eq!(s.world(p), world);
        s.zoom_to(1000., p);
        assert_eq!(s.zoom, MAX_ZOOM);
        s.zoom = 1.;
        s.zoom_by_wheel(100., p);
        assert!(
            (s.zoom - 0.9).abs() < 1e-9,
            "one wheel notch is one ZOOM_STEP"
        );
    }
    #[test]
    fn history_shares_unchanged_elements() {
        let mut s = scene();
        for _ in 0..5 {
            rect(&mut s);
        }
        s.tool = Tool::Freehand;
        s.pointer_down((0., 0.), false, false, false);
        for i in 0..200 {
            s.pointer_move((i as f64, (i as f64 * 0.1).sin() * 20.), false, false);
        }
        s.pointer_up((200., 0.), false, false);
        let stroke = s.elements.len() - 1;
        let samples = |e: &Element| match e.geometry() {
            Geometry::Stroke { points, .. } => points.clone(),
            _ => unreachable!(),
        };
        let original = samples(&s.elements[stroke]);
        s.selected = [stroke].into();
        for _ in 0..10 {
            s.nudge(1., 0.);
        }
        assert!(Rc::ptr_eq(&original, &samples(&s.elements[stroke])));
        for snapshot in s.undo.iter().filter(|snapshot| snapshot.len() >= 5) {
            assert!(
                snapshot[..5]
                    .iter()
                    .zip(&s.elements[..5])
                    .all(|(a, b)| Rc::ptr_eq(a, b)),
                "unchanged elements are shared, not copied"
            );
        }
        s.duplicate((10., 10.));
        assert_ne!(s.elements[stroke].seed(), s.elements.last().unwrap().seed());
    }
    #[test]
    fn slider_drag_is_one_undo_step() {
        let mut s = scene();
        rect(&mut s);
        s.selected = [0].into();
        let original = s.elements[0].style().width;
        for w in [3., 4., 5., 6.5] {
            s.restyle_live("width", |st| st.width = w);
        }
        assert_eq!(s.elements[0].style().width, 6.5);
        s.restyle_live("roughness", |st| st.roughness = 2.);
        s.undo();
        assert_eq!(s.elements[0].style().roughness, 1.);
        assert_eq!(s.elements[0].style().width, 6.5);
        s.undo();
        assert_eq!(s.elements[0].style().width, original);
        // Anything else in between starts a new step.
        s.redo();
        s.selected = [0].into();
        s.restyle_live("width", |st| st.width = 8.);
        s.undo();
        assert_eq!(s.elements[0].style().width, 6.5);
    }
    #[test]
    fn zoom_to_fit_never_zooms_in_past_100_percent() {
        let mut s = scene();
        rect(&mut s);
        s.zoom_fit(1000., 800.);
        assert_eq!(s.zoom, 1.);
        assert_eq!(s.screen((60., 50.)), (500., 400.));
    }
    #[test]
    fn multiline_text_and_empty_edit_history() {
        let mut s = scene();
        s.begin_text((10., 10.), None);
        *s.editing.as_mut().unwrap().text_mut().unwrap() = "hello\nworld".into();
        s.commit_text();
        assert_eq!(s.elements.len(), 1);
        s.undo();
        assert!(s.elements.is_empty());
        s.redo();
        s.begin_text((0., 0.), Some(0));
        s.editing.as_mut().unwrap().text_mut().unwrap().clear();
        s.commit_text();
        assert!(s.elements.is_empty());
        s.undo();
        assert_eq!(s.elements.len(), 1);
    }
}
