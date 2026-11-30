//! Verus formal proofs of newly surfaced implicit invariants:
//! 1. Binary search on normalized zero-extents is equivalent to linear membership.
//! 2. FNV-1a zero-byte power-folding (`h * P^n mod 2^64`) equals byte-by-byte FNV-1a over zeros.
//! 3. Single-page subtraction reduces normalized extent count by at most 1 (soundness of temporary limit).
//! 4. Superblock non-overlap invariant: `db_base_offset >= SUPERBLOCK_SIZE` guarantees every
//!    logical page write `[db_base_offset + p * 16384, ...)` is strictly disjoint from `[0, 65536)`.

use vstd::prelude::*;

verus! {

spec fn page_size() -> nat {
    16_384
}

spec fn superblock_size() -> nat {
    65_536
}

spec fn fnv_prime() -> nat {
    0x0000_0100_0000_01b3
}

spec fn mod64() -> nat {
    0x1_0000_0000_0000_0000
}

struct ZeroExtent {
    start_page: nat,
    end_page: nat,
}

spec fn extent_contains(e: ZeroExtent, p: nat) -> bool {
    e.start_page <= p && p < e.end_page
}

spec fn normalized(extents: Seq<ZeroExtent>) -> bool {
    (forall|i: int| 0 <= i && i < extents.len()
        ==> extents[i].start_page < extents[i].end_page)
    && (forall|l: int, r: int| 0 <= l && l < r && r < extents.len()
        ==> extents[l].end_page < extents[r].start_page)
}

spec fn linear_contains(extents: Seq<ZeroExtent>, p: nat) -> bool {
    exists|i: int| 0 <= i && i < extents.len() && extent_contains(extents[i], p)
}

spec fn binary_search_rec(extents: Seq<ZeroExtent>, lo: int, hi: int, p: nat) -> bool
    decreases (if hi > lo { hi - lo } else { 0 }),
{
    if lo >= hi {
        false
    } else {
        let mid = lo + (hi - lo) / 2;
        if p < extents[mid].start_page {
            binary_search_rec(extents, lo, mid, p)
        } else if p >= extents[mid].end_page {
            binary_search_rec(extents, mid + 1, hi, p)
        } else {
            true
        }
    }
}

proof fn binary_search_rec_equiv(extents: Seq<ZeroExtent>, lo: int, hi: int, p: nat)
    requires
        normalized(extents),
        0 <= lo,
        lo <= hi,
        hi <= extents.len(),
        forall|i: int| 0 <= i && i < lo ==> extents[i].end_page <= p,
        forall|i: int| hi <= i && i < extents.len() ==> p < extents[i].start_page,
    ensures
        binary_search_rec(extents, lo, hi, p) == linear_contains(extents, p),
    decreases hi - lo,
{
    if lo >= hi {
        assert forall|i: int| 0 <= i && i < extents.len() implies !extent_contains(extents[i], p) by {
            if i < lo {
                assert(extents[i].end_page <= p);
            } else {
                assert(p < extents[i].start_page);
            }
        };
    } else {
        let mid = lo + (hi - lo) / 2;
        if p < extents[mid].start_page {
            assert forall|i: int| mid <= i && i < extents.len() implies p < extents[i].start_page by {
                if i > mid {
                    assert(extents[mid].end_page < extents[i].start_page);
                    assert(extents[mid].start_page < extents[mid].end_page);
                }
            };
            binary_search_rec_equiv(extents, lo, mid, p);
        } else if p >= extents[mid].end_page {
            assert forall|i: int| 0 <= i && i < mid + 1 implies extents[i].end_page <= p by {
                if i < mid {
                    assert(extents[i].end_page < extents[mid].start_page);
                    assert(extents[mid].start_page < extents[mid].end_page);
                }
            };
            binary_search_rec_equiv(extents, mid + 1, hi, p);
        } else {
            assert(extent_contains(extents[mid], p));
        }
    }
}

proof fn binary_search_matches_linear_contains(extents: Seq<ZeroExtent>, p: nat)
    requires
        normalized(extents),
    ensures
        binary_search_rec(extents, 0, extents.len() as int, p) == linear_contains(extents, p),
{
    binary_search_rec_equiv(extents, 0, extents.len() as int, p);
}

// --- 2. FNV-1a zero-byte power-folding equivalence ---

spec fn mul_mod64(a: nat, b: nat) -> nat {
    (a * b) % mod64()
}

spec fn fold_zeros_bytewise(h: nat, n: nat) -> nat
    decreases n,
{
    if n == 0 {
        h % mod64()
    } else {
        mul_mod64(fold_zeros_bytewise(h, (n - 1) as nat), fnv_prime())
    }
}

spec fn pow_mod64(base: nat, exp: nat) -> nat
    decreases exp,
{
    if exp == 0 {
        1
    } else {
        mul_mod64(pow_mod64(base, (exp - 1) as nat), base)
    }
}

proof fn mul_mod64_assoc(a: nat, b: nat, c: nat)
    ensures
        mul_mod64(mul_mod64(a, b), c) == mul_mod64(a, mul_mod64(b, c)),
{
    let m = mod64() as int;
    vstd::arithmetic::div_mod::lemma_mul_mod_noop_left((a * b) as int, c as int, m);
    vstd::arithmetic::div_mod::lemma_mul_mod_noop_right(a as int, (b * c) as int, m);
    assert((a * b) * c == a * (b * c)) by (nonlinear_arith);
}

proof fn fnv1a_fold_zeros_equals_power_mul(h: nat, n: nat)
    ensures
        fold_zeros_bytewise(h, n) == mul_mod64(h, pow_mod64(fnv_prime(), n)),
    decreases n,
{
    if n == 0 {
        assert(mul_mod64(h, 1) == h % mod64()) by (nonlinear_arith);
    } else {
        fnv1a_fold_zeros_equals_power_mul(h, (n - 1) as nat);
        mul_mod64_assoc(h, pow_mod64(fnv_prime(), (n - 1) as nat), fnv_prime());
    }
}

// --- 3. Single-page subtraction reduces extent count by at most 1 ---

spec fn subtract_one_page(extents: Seq<ZeroExtent>, p: nat) -> Seq<ZeroExtent>
    decreases extents.len(),
{
    if extents.len() == 0 {
        Seq::empty()
    } else {
        let e = extents[0];
        let rest = subtract_one_page(extents.subrange(1, extents.len() as int), p);
        if p < e.start_page || p >= e.end_page {
            seq![e] + rest
        } else if e.start_page == p && e.end_page == p + 1 {
            rest
        } else if e.start_page == p {
            seq![ZeroExtent { start_page: p + 1, end_page: e.end_page }] + rest
        } else if e.end_page == p + 1 {
            seq![ZeroExtent { start_page: e.start_page, end_page: p }] + rest
        } else {
            seq![
                ZeroExtent { start_page: e.start_page, end_page: p },
                ZeroExtent { start_page: p + 1, end_page: e.end_page },
            ] + rest
        }
    }
}

proof fn subtract_one_page_drops_at_most_one(extents: Seq<ZeroExtent>, p: nat)
    requires
        normalized(extents),
    ensures
        subtract_one_page(extents, p).len() + 1 >= extents.len(),
    decreases extents.len(),
{
    if extents.len() == 0 {
    } else {
        let e = extents[0];
        let tail = extents.subrange(1, extents.len() as int);
        assert forall|i: int| 0 <= i && i < tail.len() implies tail[i].start_page < tail[i].end_page by {
            assert(tail[i] == extents[i + 1]);
        };
        assert forall|l: int, r: int| 0 <= l && l < r && r < tail.len()
            implies tail[l].end_page < tail[r].start_page by {
            assert(tail[l] == extents[l + 1]);
            assert(tail[r] == extents[r + 1]);
        };
        if p < e.start_page || p >= e.end_page {
            subtract_one_page_drops_at_most_one(tail, p);
        } else {
            // Since extents is normalized and p is inside extents[0], p cannot be in any tail extent!
            assert forall|i: int| 0 <= i && i < tail.len() implies p < tail[i].start_page by {
                assert(tail[i] == extents[i + 1]);
                assert(extents[0].end_page < extents[i + 1].start_page);
            };
            subtract_one_page_disjoint_preserves_len(tail, p);
        }
    }
}

proof fn subtract_one_page_disjoint_preserves_len(extents: Seq<ZeroExtent>, p: nat)
    requires
        forall|i: int| 0 <= i && i < extents.len() ==> p < extents[i].start_page,
    ensures
        subtract_one_page(extents, p).len() == extents.len(),
    decreases extents.len(),
{
    if extents.len() > 0 {
        let tail = extents.subrange(1, extents.len() as int);
        assert forall|i: int| 0 <= i && i < tail.len() implies p < tail[i].start_page by {
            assert(tail[i] == extents[i + 1]);
        };
        subtract_one_page_disjoint_preserves_len(tail, p);
    }
}

// --- 4. Superblock non-overlap invariant ---

proof fn db_pages_disjoint_from_superblock(db_base_offset: nat, page_no: nat)
    requires
        db_base_offset >= superblock_size(),
    ensures
        db_base_offset + page_no * page_size() >= superblock_size(),
{
}

}
