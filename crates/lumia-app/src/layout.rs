pub(crate) const STATUS_BAR_HEIGHT: f32 = 36.0;
pub(crate) const STATUS_CONTROL_HEIGHT: f32 = 24.0;
/// Small gap between a status-bar popup and the bar's top edge.
pub(crate) const STATUS_MENU_GAP: f32 = 4.0;
/// Distance from the status bar's bottom edge to the bottom edge of popups
/// anchored to the bar, so they clear the bar with a gap.
pub(crate) const STATUS_MENU_BOTTOM: f32 = STATUS_BAR_HEIGHT + STATUS_MENU_GAP;
/// Distance from a status-bar control's bottom edge to the bottom edge of its
/// popup, lifting it clear of the bar's top edge with a gap.
pub(crate) const STATUS_MENU_CONTROL_OFFSET: f32 =
    STATUS_CONTROL_HEIGHT + (STATUS_BAR_HEIGHT - STATUS_CONTROL_HEIGHT) / 2.0 + STATUS_MENU_GAP;
pub(crate) const EDIT_PANEL_WIDTH: f32 = 320.0;
pub(crate) const PLUGIN_PANEL_WIDTH: f32 = 288.0;
pub(crate) const ZOOM_BUTTON_WIDTH: f32 = 80.0;
pub(crate) const ZOOM_MENU_WIDTH: f32 = 148.0;
pub(crate) const ZOOM_MENU_RIGHT: f32 = 48.0;
pub(crate) const ZOOM_MENU_ITEM_HEIGHT: f32 = 28.0;
pub(crate) const ZOOM_MENU_HEIGHT: f32 = 16.0 + 9.0 * ZOOM_MENU_ITEM_HEIGHT;
pub(crate) const ZOOM_MENU_HOVER_MARGIN: f32 = 12.0;
pub(crate) const EDIT_MENU_WIDTH: f32 = 184.0;
pub(crate) const EDIT_MENU_ITEM_HEIGHT: f32 = 30.0;
/// Height of the edit menu popup, including padding and room for the
/// "unavailable" note, used to size its hover keep-open zone.
pub(crate) const EDIT_MENU_HEIGHT: f32 = 16.0 + 3.0 * EDIT_MENU_ITEM_HEIGHT;
pub(crate) const APP_TITLE: &str = "Lumia";
