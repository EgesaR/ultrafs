use im::HashMap;

use crate::cli::ui::{Status, print_status};
use crate::graph::state::FsState;

#[derive(Debug, Clone)]
pub struct Branch {
    pub name: String,
    // Maps filenames to their root Merkle DAG node hashes
    pub index: HashMap<String, [u8; 32]>,
}

pub struct DagBranchManager {
    pub branches: HashMap<String, Branch>,
    pub active_branch: String,
    // Sector reference counts for Copy-on-Write (CoW) garbage collection
    pub sector_ref_counts: HashMap<usize, usize>,
}

impl DagBranchManager {
    pub fn new(default_branch: &str) -> Self {
        let mut branches = HashMap::new();
        branches.insert(
            default_branch.to_string(),
            Branch {
                name: default_branch.to_string(),
                index: HashMap::new(),
            },
        );

        Self {
            branches,
            active_branch: default_branch.to_string(),
            sector_ref_counts: HashMap::new(),
        }
    }

    /// Forks an existing branch instantly with O(1) pointer dupulication (Zero-Copy)
    pub fn fork_branch(
        &mut self,
        source_branch: &str,
        new_branch_name: &str,
    ) -> Result<(), String> {
        let source = self
            .branches
            .get(source_branch)
            .ok_or_else(|| format!("Source branch '{}' not found", source_branch))?;

        // Duplicate only the index pointers (O(1) operation)
        let forked_index = source.index.clone();

        self.branches.insert(
            new_branch_name.to_string(),
            Branch {
                name: new_branch_name.to_string(),
                index: forked_index,
            },
        );

        self.switch_branch(new_branch_name);
        Ok(())
    }

    pub fn switch_branch(&mut self, branch_name: &str) {
        if self.branches.contains_key(branch_name) {
            self.active_branch = branch_name.to_string();
        }
    }
}

pub fn handle_merge(
    state: &mut FsState,
    allocator: &std::sync::Arc<crate::hardware::allocator::BlockAllocator>,
    parts: &[&str],
) {
    let Some(&source_branch) = parts.get(1) else {
        print_status(Status::Error, "Usage: merge <source_branch>");
        return;
    };

    let target_branch = state.branch_manager.active_branch.clone();

    match state.branch_manager.merge_into_active(
        source_branch,
        &state.nodes,
        &mut state.block_refs,
        allocator,
    ) {
        Ok(count) => {
            // Sync global index pointers for merged entries
            if let Some(branch) = state.branch_manager.branches.get(&target_branch) {
                for (name, hash) in &branch.index {
                    state.index.insert(name.clone(), *hash);
                }
            }
            state.auto_checkpoint();
            print_status(
                Status::Success,
                &format!(
                    "Merged '{}' into '{}' ({} file pointers updated).",
                    source_branch, target_branch, count
                ),
            );
        }
        Err(err) => {
            print_status(Status::Error, &err);
        }
    }
}
