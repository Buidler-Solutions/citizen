"use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.dedupeByHeight = dedupeByHeight;
exports.sortByHeightDesc = sortByHeightDesc;
exports.mergePaginatedBlocks = mergePaginatedBlocks;
exports.isRestoredStateCompatible = isRestoredStateCompatible;
exports.mergeWithInitialBlocksState = mergeWithInitialBlocksState;
function dedupeByHeight(items) {
    const seen = new Set();
    return items.filter((item) => {
        if (seen.has(item.height)) {
            return false;
        }
        seen.add(item.height);
        return true;
    });
}
function sortByHeightDesc(items) {
    return [...items].sort((a, b) => b.height - a.height);
}
function mergePaginatedBlocks(existing, incoming) {
    return dedupeByHeight([...existing, ...incoming]);
}
function blockIdentity(block) {
    return [
        block.header.prev_hash,
        block.header.entry_root,
        block.header.commit_proof.aggregated_signature,
        String(block.header.timestamp),
        String(block.entry_count),
    ].join('|');
}
function isRestoredStateCompatible(initialItems, restoredItems) {
    if (initialItems.length === 0 || restoredItems.length === 0) {
        return true;
    }
    const initialByHeight = new Map(initialItems.map((item) => [item.height, item]));
    let hasOverlap = false;
    for (const restored of restoredItems) {
        const current = initialByHeight.get(restored.height);
        if (!current) {
            continue;
        }
        hasOverlap = true;
        if (blockIdentity(current) !== blockIdentity(restored)) {
            return false;
        }
    }
    if (!hasOverlap) {
        const initialMaxHeight = Math.max(...initialItems.map((item) => item.height));
        const restoredMaxHeight = Math.max(...restoredItems.map((item) => item.height));
        if (restoredMaxHeight > initialMaxHeight) {
            return false;
        }
    }
    return true;
}
function mergeWithInitialBlocksState(initial, restored) {
    return {
        items: mergePaginatedBlocks(initial.items, restored.items),
        nextCursor: restored.nextCursor ?? initial.nextCursor,
        hasMore: initial.hasMore || restored.hasMore,
    };
}
