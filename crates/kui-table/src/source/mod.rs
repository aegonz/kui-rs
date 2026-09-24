mod change;
mod column;
mod column_index;
mod data;
mod demand;
mod in_memory;
mod intent;
mod load_state;
mod patterned;
mod slot_map;
mod tiled;

pub(crate) use change::ChangeBroadcaster;

pub use change::*;
pub use column::*;
pub use data::*;
pub use demand::*;
pub use in_memory::*;
pub use intent::*;
pub use load_state::*;
pub use patterned::*;
pub use tiled::*;

use kui::composites::AxisRange;
use smallvec::SmallVec;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableRetryRequest<ColumnKey> {
    pub token: IntentToken,
    pub data_generation: u64,
    pub rows: SmallVec<[AxisRange; 4]>,
    pub columns: ChangedColumns<ColumnKey>,
}
