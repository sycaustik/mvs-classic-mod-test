//! Local UE5 Relaunch inspector (`mvs-import inspect-relaunch`): delegates to `mvs_import::relaunch::run_inspect`.

use super::Res;

pub fn cmd_inspect_relaunch(args: &mut Vec<String>) -> Res<()> {
    mvs_import::relaunch::run_inspect(std::mem::take(args))
}
