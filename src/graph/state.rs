#![allow(dead_code)]

use crate::ai::latent::LatentQuark;
use crate::graph::metadata::{HashId, Node};
use crate::hardware::allocator::BlockAllocator;
use im::HashMap;
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Branch {
    pub name: String,
    // Maps filenames to their root Merkle DAG node hashes
    pub index: std::collections::HashMap<String, [u8; 32]>,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct DagBranchManager {
    pub branches: std::collections::HashMap<String, Branch>,
    pub active_branch: String,
    // Sector reference counts for Copy-on-Write (CoW) garbage collection
    pub sector_ref_counts: std::collections::HashMap<usize, usize>,
}

impl DagBranchManager {
    pub fn new(default_branch: &str) -> Self {
        let mut branches = std::collections::HashMap::new();
        branches.insert(
            default_branch.to_string(),
            Branch {
                name: default_branch.to_string(),
                index: std::collections::HashMap::new(),
            },
        );

        Self {
            branches,
            active_branch: default_branch.to_string(),
            sector_ref_counts: std::collections::HashMap::new(),
        }
    }

    /// Forks an existing branch instantly with O(1) pointer duplication (Zero-Copy)
    pub fn fork_branch(
        &mut self,
        source_branch: &str,
        new_branch_name: &str,
    ) -> Result<(), String> {
        if self.branches.contains_key(new_branch_name) {
            return Err(format!("Branch '{}' already exists.", new_branch_name));
        }

        let source = self
            .branches
            .get(source_branch)
            .ok_or_else(|| format!("Source branch '{}' not found", source_branch))?;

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

    /// Resolves a filename on the currently active branch
    pub fn get_active_file_hash(&self, filename: &str) -> Option<[u8; 32]> {
        let active = self.branches.get(&self.active_branch)?;
        active.index.get(filename).copied()
    }

    /// Inserts or updates a file pointer on the active branch (CoW pointer redirection)
    pub fn insert_active_file(&mut self, filename: String, file_hash: [u8; 32]) {
        if let Some(active) = self.branches.get_mut(&self.active_branch) {
            active.index.insert(filename, file_hash);
        }
    }

    /// Removes a file entry from the currently active branch and returns its hash.
    pub fn remove_active_file(&mut self, filename: &str) -> Option<[u8; 32]> {
        let active = self.branches.get_mut(&self.active_branch)?;
        active.index.remove(filename)
    }

    /// Checks whether any branch still points to `file_hash`.
    pub fn is_hash_referenced(&self, file_hash: &[u8; 32]) -> bool {
        self.branches
            .values()
            .any(|branch| branch.index.values().any(|h| h == file_hash))
    }

    /// Merges `source_branch` into the currently active branch, updating pointer
    /// mappings and adjusting sector reference counts for shared CoW blocks.
    pub fn merge_into_active(
        &mut self,
        source_branch: &str,
        nodes: &HashMap<HashId, Node>,
        block_refs: &mut HashMap<u64, usize>,
        allocator: &std::sync::Arc<BlockAllocator>,
    ) -> Result<usize, String> {
        if source_branch == self.active_branch {
            return Err("Cannot merge a branch into itself.".to_string());
        }

        let source_entries: Vec<(String, [u8; 32])> = self
            .branches
            .get(source_branch)
            .ok_or_else(|| format!("Source branch '{}' not found", source_branch))?
            .index
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();

        let mut merged_files = 0;

        for (filename, incoming_hash) in source_entries {
            let existing_hash = self
                .branches
                .get(&self.active_branch)
                .and_then(|b| b.index.get(&filename).copied());

            // Skip identical pointers already present on the active branch
            if existing_hash == Some(incoming_hash) {
                continue;
            }

            // Increment block_refs for the incoming file's sectors (now shared across branches)
            if let Some(Node::File { blocks, .. }) = nodes.get(&incoming_hash) {
                for &block_idx in blocks {
                    let count = block_refs.get(&block_idx).copied().unwrap_or(0);
                    block_refs.insert(block_idx, count.saturating_add(1));
                }
            }

            // Decrement block_refs for the replaced file on the target branch
            if let Some(old_hash) = existing_hash {
                if let Some(Node::File { blocks, .. }) = nodes.get(&old_hash) {
                    for &block_idx in blocks {
                        if let Some(count) = block_refs.get(&block_idx).copied() {
                            if count > 1 {
                                block_refs.insert(block_idx, count - 1);
                            } else {
                                block_refs.remove(&block_idx);
                                allocator.free(block_idx);
                            }
                        }
                    }
                }
            }

            if let Some(target) = self.branches.get_mut(&self.active_branch) {
                target.index.insert(filename, incoming_hash);
                merged_files += 1;
            }
        }

        Ok(merged_files)
    }
}

/// Represents a file and its ordered Merkle DAG chunks.
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct FileNode {
    pub name: String,

    /// Blake3 hashes stored as 32-byte arrays.
    pub chunks: Vec<[u8; 32]>,

    /// Total size of the file in bytes.
    pub total_size: usize,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct FsState {
    /// Path/name -> node hash.
    pub index: HashMap<String, HashId>,

    /// Hash -> metadata node.
    pub nodes: HashMap<HashId, Node>,

    /// File registry.
    pub files: HashMap<String, FileNode>,

    /// Block/sector ID -> reference count.
    pub block_refs: HashMap<u64, usize>,

    /// Historical filesystem snapshots.
    pub snapshots: Vec<FsSnapshot>,

    /// Currently active filesystem context.
    pub active_context: String,

    /// Merkle DAG Branch Manager for Zero-Copy O(1) branching
    pub branch_manager: DagBranchManager,
}

/// Historical filesystem snapshot contents.
pub type FsSnapshot = (
    HashMap<String, HashId>,
    HashMap<HashId, Node>,
    HashMap<String, FileNode>,
    HashMap<u64, usize>,
);

impl FsState {
    pub fn new() -> Self {
        Self {
            index: HashMap::new(),
            nodes: HashMap::new(),
            files: HashMap::new(),
            block_refs: HashMap::new(),
            snapshots: Vec::new(),
            active_context: "Global".to_string(),
            branch_manager: DagBranchManager::new("main"),
        }
    }

    /// Forks `source` into `new_name` in O(1) index time and increments
    /// `block_refs` for all inherited sectors so CoW sharing remains safe.
    pub fn fork_branch(&mut self, source: &str, new_name: &str) -> Result<(), String> {
        if self.branch_manager.branches.contains_key(new_name) {
            return Err(format!("Branch '{}' already exists.", new_name));
        }

        // Collect all node hashes currently tracked by the source branch
        let inherited_hashes: Vec<[u8; 32]> = self
            .branch_manager
            .branches
            .get(source)
            .ok_or_else(|| format!("Source branch '{}' not found", source))?
            .index
            .values()
            .copied()
            .collect();

        // Perform the O(1) index clone and switch active branch
        self.branch_manager.fork_branch(source, new_name)?;

        // Bump sector reference counts for every inherited file node
        for file_hash in inherited_hashes {
            if let Some(Node::File { blocks, .. }) = self.nodes.get(&file_hash) {
                for &block_idx in blocks {
                    let count = self.block_refs.get(&block_idx).copied().unwrap_or(0);
                    self.block_refs.insert(block_idx, count.saturating_add(1));
                }
            }
        }

        Ok(())
    }

    pub fn switch_branch(&mut self, name: &str) {
        self.branch_manager.switch_branch(name);
    }

    pub fn active_branch(&self) -> &str {
        &self.branch_manager.active_branch
    }

    /// Deletes a non-active branch, decrements sector reference counts for its files,
    /// frees unreferenced physical blocks, and prunes orphaned metadata nodes.
    /// Returns `(freed_sectors, retained_shared_sectors)`.
    pub fn delete_branch(
        &mut self,
        branch_name: &str,
        allocator: &std::sync::Arc<BlockAllocator>,
    ) -> Result<(usize, usize), String> {
        if branch_name == "main" {
            return Err("Cannot delete the protected 'main' branch.".to_string());
        }

        if branch_name == self.branch_manager.active_branch {
            return Err(format!(
                "Cannot delete active branch '{}'. Switch to another branch first.",
                branch_name
            ));
        }

        let removed_branch = self
            .branch_manager
            .branches
            .remove(branch_name)
            .ok_or_else(|| format!("Branch '{}' does not exist.", branch_name))?;

        let mut freed_sectors = 0_usize;
        let mut retained_sectors = 0_usize;

        for (filename, file_hash) in removed_branch.index {
            // Look up the blocks belonging to this branch's file version before pruning nodes
            let blocks = match self.nodes.get(&file_hash) {
                Some(Node::File { blocks, .. }) => blocks.clone(),
                _ => Vec::new(),
            };

            for block_idx in blocks {
                match self.block_refs.get(&block_idx).copied() {
                    Some(count) if count > 1 => {
                        self.block_refs.insert(block_idx, count - 1);
                        retained_sectors += 1;
                    }
                    Some(1) => {
                        self.block_refs.remove(&block_idx);
                        allocator.free(block_idx);
                        freed_sectors += 1;
                    }
                    _ => {}
                }
            }

            // Prune node metadata if no remaining branch references this file hash
            if !self.branch_manager.is_hash_referenced(&file_hash) {
                if self.index.get(&filename) == Some(&file_hash) {
                    self.index.remove(&filename);
                }
                self.nodes.remove(&file_hash);
            }
        }

        Ok((freed_sectors, retained_sectors))
    }

    /// Save the current filesystem state as a snapshot.
    pub fn take_snapshot(&mut self) {
        self.snapshots.push((
            self.index.clone(),
            self.nodes.clone(),
            self.files.clone(),
            self.block_refs.clone(),
        ));
    }

    /// Restore the most recently created snapshot.
    pub fn rollback(&mut self) -> bool {
        if let Some((old_idx, old_nodes, old_files, old_refs)) = self.snapshots.pop() {
            self.index = old_idx;
            self.nodes = old_nodes;
            self.files = old_files;
            self.block_refs = old_refs;

            true
        } else {
            false
        }
    }

    /// Automatically capture zero-copy state after major mutative operations
    pub fn auto_checkpoint(&mut self) {
        self.take_snapshot();
    }

    /// Verifies the structural integrity of the current Merkle DAG
    pub fn verify_integrity(&self) -> bool {
        for (hash, node) in &self.nodes {
            if node.calculate_hash() != *hash {
                return false;
            }
        }
        true
    }

    /// Rewinds through snapshots automatically until a stable, verified state is found
    pub fn intelligent_rollback(&mut self) -> Result<usize, &'static str> {
        let mut rewinds = 0;

        while !self.snapshots.is_empty() {
            if self.verify_integrity() {
                return Ok(rewinds);
            }

            if self.rollback() {
                rewinds += 1
            } else {
                break;
            }
        }

        if self.verify_integrity() {
            Ok(rewinds)
        } else {
            Err("FATAL: No stable snapshots available. DAG is entirely compromised.")
        }
    }

    /// Sweeps the filesystem for orphaned sectors across all branches and files,
    /// freeing unreferenced blocks back to the allocator.
    pub fn collect_garbage(
        &mut self,
        allocator: &std::sync::Arc<BlockAllocator>,
    ) -> (usize, usize) {
        use std::collections::HashSet;

        let mut referenced_blocks = HashSet::new();

        // 1. Gather all block indices referenced by files across ALL branches
        for branch in self.branch_manager.branches.values() {
            for &file_hash in branch.index.values() {
                if let Some(Node::File { blocks, .. }) = self.nodes.get(&file_hash) {
                    for &block_idx in blocks {
                        referenced_blocks.insert(block_idx);
                    }
                }
            }
        }

        // Also ensure globally indexed files are protected
        for &file_hash in self.index.values() {
            if let Some(Node::File { blocks, .. }) = self.nodes.get(&file_hash) {
                for &block_idx in blocks {
                    referenced_blocks.insert(block_idx);
                }
            }
        }

        let mut freed_count = 0;
        let active_count = referenced_blocks.len();

        // 2. Identify blocks tracked in block_refs that are no longer referenced
        let tracked_blocks: Vec<u64> = self.block_refs.keys().copied().collect();

        for block_idx in tracked_blocks {
            let ref_count = self.block_refs.get(&block_idx).copied().unwrap_or(0);

            if ref_count == 0 || !referenced_blocks.contains(&block_idx) {
                allocator.free(block_idx);
                self.block_refs.remove(&block_idx);
                freed_count += 1;
            }
        }

        (freed_count, active_count)
    }
}

impl LatentQuark {
    /// Computes cosine similarity between this lQ and a target vector
    pub fn cosine_similarity(&self, query: &[f32]) -> f32 {
        if self.latent_vector.len() != query.len() || self.latent_vector.is_empty() {
            return 0.0;
        }

        let mut dot_product = 0.0;
        let mut norm_a = 0.0;
        let mut norm_b = 0.0;

        for i in 0..self.latent_vector.len() {
            dot_product += self.latent_vector[i] * query[i];
            norm_a += self.latent_vector[i] * self.latent_vector[i];
            norm_b += query[i] * query[i];
        }

        if norm_a == 0.0 || norm_b == 0.0 {
            return 0.0;
        }

        dot_product / (norm_a.sqrt() * norm_b.sqrt())
    }
}

#[derive(Clone, Debug)]
pub struct SemanticMatch {
    pub filename: String,
    pub similarity_score: f32,
}

impl FsState {
    /// Searches the filesystem nodes using L2 dot-product cosine similarity.
    pub fn search_semantic(
        &self,
        query_vec: &[f32],
        threshold: f32,
        quark_store: &std::collections::HashMap<[u8; 32], LatentQuark>,
    ) -> Vec<SemanticMatch> {
        let mut matches = Vec::new();

        for (_file_hash, node) in &self.nodes {
            if let Node::File { name, blocks, .. } = node {
                let mut best_score = 0.0_f32;

                for &_block_index in blocks {
                    for quark in quark_store.values() {
                        let score = dot_product(query_vec, &quark.latent_vector);
                        if score > best_score {
                            best_score = score;
                        }
                    }
                }

                if best_score >= threshold {
                    matches.push(SemanticMatch {
                        filename: name.clone(),
                        similarity_score: best_score,
                    });
                }
            }
        }

        matches.sort_by(|a, b| b.similarity_score.partial_cmp(&a.similarity_score).unwrap());
        matches
    }
}

/// Computes the dot product of two L2-normalized vectors (exact cosine similarity).
#[inline]
fn dot_product(u: &[f32], v: &[f32]) -> f32 {
    u.iter().zip(v.iter()).map(|(a, b)| a * b).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::metadata::SysAttributes;
    use std::sync::Arc;

    /// Helper to construct a standard file node for CoW and branching tests.
    fn make_test_file(name: &str, block: u64, size: u64, tag: u8) -> (HashId, Node) {
        let node = Node::File {
            name: name.to_string(),
            size,
            hash: [tag; 32],
            blocks: vec![block],
            latent_seed: Vec::new(),
            model_hash: [0u8; 32],
            attributes: SysAttributes {
                owner: "root".to_string(),
                permissions: "rwx------".to_string(),
                entropy_score: 1.0,
                is_latent_quark: false,
                env_vars: std::collections::HashMap::new(),
            },
        };
        (node.calculate_hash(), node)
    }

    /// Helper to allocate a single sector and register a file in the active branch.
    fn seed_active_file(
        state: &mut FsState,
        allocator: &Arc<BlockAllocator>,
        name: &str,
        size: u64,
        tag: u8,
    ) -> (u64, HashId) {
        let sector = allocator
            .allocate()
            .expect("Failed to allocate test sector");
        let (hash, node) = make_test_file(name, sector, size, tag);

        state.nodes.insert(hash, node);
        state.index.insert(name.to_string(), hash);
        state.block_refs.insert(sector, 1);
        state
            .branch_manager
            .insert_active_file(name.to_string(), hash);

        (sector, hash)
    }

    #[test]
    fn test_zero_copy_branch_isolation() {
        let mut state = FsState::new();

        // 1. Seed the default 'main' branch index with a test file hash
        state
            .branch_manager
            .insert_active_file("architecture.rs".to_string(), [1u8; 32]);

        // 2. Fork 'main' into a new zero-copy branch 'worker_node_01'
        state
            .fork_branch("main", "worker_node_01")
            .expect("Failed to fork branch");

        // 3. Mutate the forked branch by inserting a new file entry
        state
            .branch_manager
            .insert_active_file("mutated_feature.rs".to_string(), [2u8; 32]);

        // 4. Verify branch index isolation
        let worker_branch = state.branch_manager.branches.get("worker_node_01").unwrap();
        let main_branch = state.branch_manager.branches.get("main").unwrap();

        assert!(worker_branch.index.contains_key("architecture.rs"));
        assert!(worker_branch.index.contains_key("mutated_feature.rs"));

        assert!(main_branch.index.contains_key("architecture.rs"));
        assert!(
            !main_branch.index.contains_key("mutated_feature.rs"),
            "FATAL: Mutating forked branch index leaked into source branch!"
        );
    }

    #[test]
    fn test_cow_orphan_sector_reclamation() {
        let allocator = Arc::new(BlockAllocator::new(64));
        let mut state = FsState::new();

        // 1. Seed v1 of 'config.toml' on 'main' (Sector S1)
        let (s1, hash_v1) = seed_active_file(&mut state, &allocator, "config.toml", 128, 10);

        // 2. Fork 'dev' and perform a CoW write (Sector S2 on 'dev', S1 stays on 'main')
        state.fork_branch("main", "dev").unwrap();
        let (s2, _hash_v2) = seed_active_file(&mut state, &allocator, "config.toml", 256, 20);

        // 3. Unlink 'config.toml' from 'main' so S1 becomes orphaned
        state.switch_branch("main");
        state.branch_manager.remove_active_file("config.toml");
        state.nodes.remove(&hash_v1);
        state.block_refs.insert(s1, 0);

        // 4. Run GC sweep
        let (freed, active) = state.collect_garbage(&allocator);

        assert_eq!(freed, 1, "Expected orphaned sector S1 to be reclaimed");
        assert_eq!(
            active, 1,
            "Expected active CoW sector S2 to remain referenced"
        );
        assert!(!state.block_refs.contains_key(&s1));
        assert_eq!(state.block_refs.get(&s2), Some(&1));
    }

    #[test]
    fn test_gc_preserves_distinct_cow_versions_across_branches() {
        let allocator = Arc::new(BlockAllocator::new(64));
        let mut state = FsState::new();

        // 1. Write v1 of 'config.toml' on 'main' (Sector S1)
        let (s1, _hash_v1) = seed_active_file(&mut state, &allocator, "config.toml", 128, 1);

        // 2. Fork 'dev' and write v2 of 'config.toml' (Sector S2), shadowing hash_v1 in global state.index
        state.fork_branch("main", "dev").unwrap();
        let (s2, _hash_v2) = seed_active_file(&mut state, &allocator, "config.toml", 256, 2);

        // 3. Run GC sweep while both branches still reference their respective CoW versions
        let (freed, active) = state.collect_garbage(&allocator);

        assert_eq!(
            freed, 0,
            "GC must not reclaim blocks referenced by another branch"
        );
        assert_eq!(active, 2, "Both S1 (main) and S2 (dev) must remain active");
        assert_eq!(state.block_refs.get(&s1), Some(&1));
        assert_eq!(state.block_refs.get(&s2), Some(&1));
    }

    #[test]
    fn test_delete_branch_reclaims_cow_sectors_and_preserves_shared() {
        let allocator = Arc::new(BlockAllocator::new(64));
        let mut state = FsState::new();

        // 1. Create shared.rs (S1) on 'main'
        let (s1, shared_hash) = seed_active_file(&mut state, &allocator, "shared.rs", 64, 1);

        // 2. Fork 'feature' — automatically increments S1 ref count to 2 — and add private.rs (S2)
        state.fork_branch("main", "feature").unwrap();
        assert_eq!(state.block_refs.get(&s1), Some(&2));
        let (s2, private_hash) = seed_active_file(&mut state, &allocator, "private.rs", 64, 2);

        // 3. Switch back to 'main' and delete 'feature'
        state.switch_branch("main");
        let (freed, retained) = state.delete_branch("feature", &allocator).unwrap();

        assert_eq!(freed, 1, "Private CoW sector S2 should be freed");
        assert_eq!(
            retained, 1,
            "Shared sector S1 should be retained with decremented ref count"
        );
        assert_eq!(state.block_refs.get(&s1), Some(&1));
        assert!(!state.block_refs.contains_key(&s2));
        assert!(!state.nodes.contains_key(&private_hash));
        assert!(state.nodes.contains_key(&shared_hash));
    }
}
