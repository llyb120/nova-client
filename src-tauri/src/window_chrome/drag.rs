//! 只合并主窗口已经移动后的通知。Windows 仍按原速处理拖动、吸附和跨屏定位。
use std::cell::Cell;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SWP_FRAMECHANGED, SWP_HIDEWINDOW, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    WINDOWPOS,
};

#[derive(Clone, Copy, Default)]
enum Phase {
    #[default]
    Idle,
    Entered,
    Moving(Option<WINDOWPOS>),
}

#[derive(Default)]
pub(super) struct Drag(Cell<Phase>);

impl Drag {
    pub(super) const fn new() -> Self {
        Self(Cell::new(Phase::Idle))
    }

    pub(super) fn enter(&self) {
        self.0.set(Phase::Entered);
    }

    pub(super) fn moving(&self) {
        if matches!(self.0.get(), Phase::Entered) {
            self.0.set(Phase::Moving(None));
        }
    }

    pub(super) fn defer(&self, pos: &WINDOWPOS) -> bool {
        if !matches!(self.0.get(), Phase::Moving(_)) {
            return false;
        }
        // 含尺寸、层级、边框或显隐变化的通知必须立刻走原流程，尤其是跨 DPI
        // 和从最大化拖出时，DefWindowProc 还需要据此产生 WM_SIZE。
        let flags = pos.flags;
        let pure_move = flags & (SWP_NOSIZE | SWP_NOZORDER) == SWP_NOSIZE | SWP_NOZORDER
            && flags & (SWP_NOMOVE | SWP_FRAMECHANGED | SWP_SHOWWINDOW | SWP_HIDEWINDOW) == 0;
        if pure_move {
            // lParam 只在本次回调有效，保存值，绝不排队或保存传入的指针。
            self.0.set(Phase::Moving(Some(*pos)));
        } else if flags & SWP_NOMOVE == 0 || flags & SWP_NOSIZE == 0 {
            // 新位置或实际缩放已交给原窗口过程，退出时不能再发旧位置。
            self.0.set(Phase::Moving(None));
        }
        pure_move
    }

    pub(super) fn finish(&self) -> Option<WINDOWPOS> {
        // 先复位。同步交给窗口过程时可能重入。
        match self.0.take() {
            Phase::Moving(last) => last,
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn position(x: i32, flags: u32) -> WINDOWPOS {
        WINDOWPOS {
            x,
            y: -x,
            flags,
            ..Default::default()
        }
    }

    const MOVE: u32 = SWP_NOSIZE | SWP_NOZORDER;

    #[test]
    fn repeated_drags_only_deliver_the_latest_position() {
        let drag = Drag::new();
        for offset in [-2000, 0, 1000].into_iter().cycle().take(100) {
            drag.enter();
            for i in 0..1000 {
                drag.moving();
                assert!(drag.defer(&position(offset + i, MOVE)));
            }
            let last = drag.finish().unwrap();
            assert_eq!((last.x, last.y), (offset + 999, -offset - 999));
            assert!(!drag.defer(&last));
            assert!(drag.finish().is_none());
        }
    }

    #[test]
    fn programmatic_moves_and_edge_resizes_pass_through() {
        let drag = Drag::new();
        drag.moving();
        assert!(!drag.defer(&position(1, MOVE)));
        drag.enter();
        assert!(!drag.defer(&position(2, SWP_NOZORDER)));
        assert!(!drag.defer(&position(3, MOVE)));
        assert!(drag.finish().is_none());
    }

    #[test]
    fn mixed_changes_supersede_the_deferred_move() {
        for flags in [
            SWP_NOZORDER,
            SWP_NOSIZE,
            SWP_NOMOVE | SWP_NOZORDER,
            MOVE | SWP_FRAMECHANGED,
            MOVE | SWP_SHOWWINDOW,
            MOVE | SWP_HIDEWINDOW,
        ] {
            let drag = Drag::new();
            drag.enter();
            drag.moving();
            assert!(drag.defer(&position(42, MOVE)));
            assert!(!drag.defer(&position(43, flags)));
            assert!(drag.finish().is_none());
        }
    }

    #[test]
    fn unrelated_noop_does_not_drop_the_final_position() {
        let drag = Drag::new();
        drag.enter();
        drag.moving();
        assert!(drag.defer(&position(-800, MOVE)));
        assert!(!drag.defer(&position(0, MOVE | SWP_NOMOVE)));
        assert_eq!(drag.finish().unwrap().x, -800);
    }
}
