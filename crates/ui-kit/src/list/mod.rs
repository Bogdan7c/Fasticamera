//! Сгруппированный список в духе iOS Settings: карточки групп, строки «название — значение ›»,
//! переключатель-«пилюля», галочка выбора (решение 355). Предметной области не знает.
//!
//! Механика и вид разделены, как у кнопки: здесь — раскладка, нажатия и состояния, рисует
//! [`crate::view::list_group_items`].
//!
//! * [`PillSwitch`] — состояние и анимированный ползунок (Reduce Motion — прыжок);
//! * [`ListRow`] — нажатие по всей строке и события [`RowEvent`];
//! * [`GroupLayout`] — раскладка группы (карточка, строки, разделители, подпись, пояснение);
//! * [`ListGroup`] — раскладка + строки: области касания, сдвиг при прокрутке, события по строкам.
//!
//! Подпись, значение и пояснение сокращаются/переносятся по [`crate::text_fit`].

mod accessory;
mod error;
mod group;
mod layout;
mod pill_switch;
mod row;

pub use accessory::{CheckState, RowAccessory, SliderState, SwitchState};
pub use error::ListError;
pub use group::{GroupOutcome, ListGroup};
pub use layout::{AccessoryLayout, GroupLayout, GroupPlacement, GroupSpec, PlacedLine, RowLayout, RowSpec};
pub use pill_switch::PillSwitch;
pub use row::{ListRow, RowEvent, RowOutcome, RowVisual};
