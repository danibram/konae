pub(crate) use kernel::table_column_names as table_columns;

use anyhow::Result;

use crate::state::Konae;

pub(crate) fn store(state: &Konae) -> Result<kernel::installation::database::ProtectedConnection> {
    Ok(kernel::installation::database::open(&state.data_root)?)
}
