use crate::cli::ui::{Status, print_status, print_tree};
use crate::graph::state::FsState;
use crate::hardware::allocator::BlockAllocator;
use colored::*;
use std::sync::Arc;

/// Handles zero-copy O(1) branch forking
pub fn handle_branch(state: &mut FsState, parts: &[&str]) {
    if parts.len() < 3 {
        println!(
            "{}",
            "Usage: branch <source_name> <new_branch_name>".yellow()
        );
        return;
    }
    let source = parts[1];
    let new_name = parts[2];
    match state.fork_branch(source, new_name) {
        Ok(_) => println!(
            "{}",
            format!(
                "✓ Successfully forked branch '{}' into '{}' (Zero-Copy O(1))",
                source, new_name
            )
            .green()
        ),
        Err(e) => println!("{}", format!("✗ Branch error: {}", e).red()),
    }
}

/// Handles switching the active execution branch
pub fn handle_switch(state: &mut FsState, parts: &[&str]) {
    if parts.len() < 2 {
        println!("{}", "Usage: switch <branch_name>".yellow());
        return;
    }
    let target = parts[1];
    state.switch_branch(target);
    println!(
        "{}",
        format!("✓ Active branch switched to: '{}'", state.active_branch()).green()
    );
}

/// Merges a source branch into the currently active branch
pub fn handle_merge(
    state: &mut FsState,
    allocator: &Arc<BlockAllocator>,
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

/// Deletes a non-active branch and reclaims its unreferenced CoW sectors
pub fn handle_delete_branch(
    state: &mut FsState,
    allocator: &Arc<BlockAllocator>,
    branch_name: &str,
) {
    if branch_name.is_empty() {
        print_status(
            Status::Error,
            "Usage: delete-branch <branch_name> (or branch -d <branch_name>)",
        );
        return;
    }

    match state.delete_branch(branch_name, allocator) {
        Ok((freed, retained)) => {
            state.auto_checkpoint();

            print_status(
                Status::System,
                &format!("ULTRAFS / BRANCH — deleted '{}'", branch_name),
            );
            print_tree(false, &format!("Freed {} unreferenced sectors", freed));
            print_tree(true, &format!("Retained {} shared sectors", retained));
            print_status(
                Status::Success,
                &format!("Branch '{}' deleted and state checkpointed.", branch_name),
            );
        }
        Err(err) => {
            print_status(Status::Error, &err);
        }
    }
}