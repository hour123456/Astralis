//! Pure Rust `no_std` Ed25519 digital signature implementation (RFC 8032 Section 5.1).
//!
//! Provides:
//! - Constant-time `GF(2^255 - 19)` field arithmetic (5x51-bit radix limbs)
//! - Complete twisted Edwards curve point arithmetic in extended homogeneous coordinates
//! - Canonical point compression/decompression and RFC 8032 scalar reduction mod `L`
//! - [`sign`], [`verify`], [`public_key_from_seed`]
//! - Embedded [`ASTRALIS_UPDATE_PUBKEY`] and [`dev_signing`] test/release key helper module

use crate::sha::{ct_eq, Sha512};

/// Ed25519 public key length in bytes.
pub const PUBLIC_KEY_LEN: usize = 32;

/// Ed25519 secret seed length in bytes.
pub const SEED_LEN: usize = 32;

/// Ed25519 signature length in bytes.
pub const SIGNATURE_LEN: usize = 64;

/// Default embedded Astralis OS release signing public key (Ed25519).
///
/// Corresponds to [`dev_signing::ASTRALIS_DEV_SIGNING_SEED`] for development, CI, and
/// E2E update verification workflows; production releases replace this constant with
/// the offline HSM release key.
pub const ASTRALIS_UPDATE_PUBKEY: [u8; PUBLIC_KEY_LEN] = [
    0x02, 0xed, 0xfb, 0xe7, 0xb8, 0xbc, 0x05, 0x4a, 0x31, 0x7d, 0xf7, 0x73, 0xf7, 0xa5, 0xe5, 0x38,
    0x2d, 0x59, 0x9d, 0x5d, 0x22, 0xfc, 0x1a, 0xf3, 0x57, 0x3f, 0x7b, 0x0f, 0x30, 0x47, 0xb0, 0x65,
];

/// Development/CI signing helper module containing the matching Ed25519 seed for
/// [`ASTRALIS_UPDATE_PUBKEY`], enabling E2E tests and image builders to generate real
/// cryptographically signed manifests and `.aupd` update packages.
pub mod dev_signing {
    use super::{public_key_from_seed, sign, PUBLIC_KEY_LEN, SEED_LEN, SIGNATURE_LEN};

    /// 32-byte Ed25519 seed matching [`super::ASTRALIS_UPDATE_PUBKEY`].
    pub const ASTRALIS_DEV_SIGNING_SEED: [u8; SEED_LEN] = *b"ASTRALIS-OS-DEV-RELEASE-SEED-V01";

    /// Derives the public key corresponding to [`ASTRALIS_DEV_SIGNING_SEED`].
    pub fn dev_public_key() -> [u8; PUBLIC_KEY_LEN] {
        public_key_from_seed(&ASTRALIS_DEV_SIGNING_SEED)
    }

    /// Signs `message` with [`ASTRALIS_DEV_SIGNING_SEED`], returning `(public_key, signature)`.
    pub fn dev_sign(message: &[u8]) -> ([u8; PUBLIC_KEY_LEN], [u8; SIGNATURE_LEN]) {
        sign(&ASTRALIS_DEV_SIGNING_SEED, message)
    }
}

// ============================================================================
// GF(2^255 - 19) Field Arithmetic (radix 2^51)
// ============================================================================

const MASK51: u64 = (1u64 << 51) - 1;

/// `4 * p` represented in 51-bit limbs for underflow-free subtraction when inputs `< 2^52`.
const FOUR_P0: u64 = 4 * ((1u64 << 51) - 19);
const FOUR_P_REST: u64 = 4 * ((1u64 << 51) - 1);

/// Element of the prime field `GF(2^255 - 19)` in radix `2^51` (5 limbs).
#[derive(Clone, Copy, Debug)]
struct Fe([u64; 5]);

impl Fe {
    const ZERO: Self = Self([0, 0, 0, 0, 0]);
    const ONE: Self = Self([1, 0, 0, 0, 0]);

    /// Curve constant `d = -121665 / 121666 mod p`.
    const D: Self = Self([
        0x34dc_a135_978a_3,
        0x1a82_83b1_56eb_d,
        0x5e7a_2600_1c02_9,
        0x739c_663a_03cb_b,
        0x5203_6cee_2b6f_f,
    ]);

    /// `2 * d mod p`, used in extended Edwards point addition.
    const D2: Self = Self([
        0x69b9_426b_2f15_9,
        0x3505_0762_add7_a,
        0x3cf4_4c00_3805_2,
        0x6738_cc74_0797_7,
        0x2406_d9dc_56df_f,
    ]);

    /// Principal square root of `-1` mod `p`: `2^((p - 1) / 4) mod p`.
    const SQRT_M1: Self = Self([
        0x61b2_74a0_ea0b_0,
        0x0d5a_5fc8_f189_d,
        0x7ef5_e9cb_d0c6_0,
        0x7859_5a68_04c9_e,
        0x2b83_2480_4fc1_d,
    ]);

    /// Base point `x_B` coordinate.
    const BX: Self = Self([
        0x62d6_08f2_5d51_a,
        0x412a_4b4f_6592_a,
        0x75b7_171a_4b31_d,
        0x1ff6_0527_118f_e,
        0x2169_36d3_cd6e_5,
    ]);

    /// Base point `y_B = 4/5 mod p` coordinate.
    const BY: Self = Self([
        0x6666_6666_6665_8,
        0x4ccc_cccc_cccc_c,
        0x1999_9999_9999_9,
        0x3333_3333_3333_3,
        0x6666_6666_6666_6,
    ]);

    #[inline]
    fn reduce_limbs(mut l: [u64; 5]) -> Self {
        let c0 = l[0] >> 51;
        l[0] &= MASK51;
        l[1] += c0;

        let c1 = l[1] >> 51;
        l[1] &= MASK51;
        l[2] += c1;

        let c2 = l[2] >> 51;
        l[2] &= MASK51;
        l[3] += c2;

        let c3 = l[3] >> 51;
        l[3] &= MASK51;
        l[4] += c3;

        let c4 = l[4] >> 51;
        l[4] &= MASK51;
        l[0] += c4 * 19;

        let c0 = l[0] >> 51;
        l[0] &= MASK51;
        l[1] += c0;

        Self(l)
    }

    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self::reduce_limbs([
            self.0[0] + rhs.0[0],
            self.0[1] + rhs.0[1],
            self.0[2] + rhs.0[2],
            self.0[3] + rhs.0[3],
            self.0[4] + rhs.0[4],
        ])
    }

    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self::reduce_limbs([
            self.0[0] + FOUR_P0 - rhs.0[0],
            self.0[1] + FOUR_P_REST - rhs.0[1],
            self.0[2] + FOUR_P_REST - rhs.0[2],
            self.0[3] + FOUR_P_REST - rhs.0[3],
            self.0[4] + FOUR_P_REST - rhs.0[4],
        ])
    }

    #[inline]
    fn neg(self) -> Self {
        Self::ZERO.sub(self)
    }

    #[inline]
    fn mul(self, rhs: Self) -> Self {
        let a0 = self.0[0] as u128;
        let a1 = self.0[1] as u128;
        let a2 = self.0[2] as u128;
        let a3 = self.0[3] as u128;
        let a4 = self.0[4] as u128;

        let b0 = rhs.0[0] as u128;
        let b1 = rhs.0[1] as u128;
        let b2 = rhs.0[2] as u128;
        let b3 = rhs.0[3] as u128;
        let b4 = rhs.0[4] as u128;

        let b1_19 = b1 * 19;
        let b2_19 = b2 * 19;
        let b3_19 = b3 * 19;
        let b4_19 = b4 * 19;

        let t0 = a0 * b0 + a1 * b4_19 + a2 * b3_19 + a3 * b2_19 + a4 * b1_19;
        let t1 = a0 * b1 + a1 * b0 + a2 * b4_19 + a3 * b3_19 + a4 * b2_19;
        let t2 = a0 * b2 + a1 * b1 + a2 * b0 + a3 * b4_19 + a4 * b3_19;
        let t3 = a0 * b3 + a1 * b2 + a2 * b1 + a3 * b0 + a4 * b4_19;
        let t4 = a0 * b4 + a1 * b3 + a2 * b2 + a3 * b1 + a4 * b0;

        let c0 = t0 >> 51;
        let r0 = (t0 as u64) & MASK51;
        let t1 = t1 + c0;

        let c1 = t1 >> 51;
        let r1 = (t1 as u64) & MASK51;
        let t2 = t2 + c1;

        let c2 = t2 >> 51;
        let r2 = (t2 as u64) & MASK51;
        let t3 = t3 + c2;

        let c3 = t3 >> 51;
        let r3 = (t3 as u64) & MASK51;
        let t4 = t4 + c3;

        let c4 = t4 >> 51;
        let r4 = (t4 as u64) & MASK51;

        let t0 = (r0 as u128) + c4 * 19;
        let c0 = t0 >> 51;
        let r0 = (t0 as u64) & MASK51;
        let r1 = r1 + (c0 as u64);

        let c1 = r1 >> 51;
        let r1 = r1 & MASK51;
        let r2 = r2 + c1;

        Self([r0, r1, r2, r3, r4])
    }

    #[inline]
    fn square(self) -> Self {
        self.mul(self)
    }

    #[inline]
    fn square_n(mut self, n: usize) -> Self {
        for _ in 0..n {
            self = self.square();
        }
        self
    }

    /// Computes `(self^(2^250 - 1), self^11)` via an optimal addition chain.
    fn pow_250_and_11(self) -> (Self, Self) {
        let x2 = self.square();
        let x8 = x2.square_n(2);
        let x9 = x8.mul(self);
        let x11 = x9.mul(x2);
        let x22 = x11.square();
        let x_5_0 = x22.mul(x9); // 2^5 - 1
        let x_10_0 = x_5_0.square_n(5).mul(x_5_0);
        let x_20_0 = x_10_0.square_n(10).mul(x_10_0);
        let x_40_0 = x_20_0.square_n(20).mul(x_20_0);
        let x_50_0 = x_40_0.square_n(10).mul(x_10_0);
        let x_100_0 = x_50_0.square_n(50).mul(x_50_0);
        let x_200_0 = x_100_0.square_n(100).mul(x_100_0);
        let x_250_0 = x_200_0.square_n(50).mul(x_50_0);
        (x_250_0, x11)
    }

    /// Computes `self^(2^252 - 3) mod p = self^((p - 5) / 8) mod p`.
    fn pow_22523(self) -> Self {
        let (x_250_0, _) = self.pow_250_and_11();
        x_250_0.square_n(2).mul(self)
    }

    /// Multiplicative inverse `self^(p - 2) mod p` (`0` maps to `0`).
    fn inv(self) -> Self {
        let (x_250_0, x11) = self.pow_250_and_11();
        x_250_0.square_n(5).mul(x11)
    }

    /// Constant-time conditional select: returns `b` if `choice == 1`, else `a`.
    #[inline]
    fn ct_select(a: Self, b: Self, choice: u64) -> Self {
        let mask = 0u64.wrapping_sub(choice & 1);
        Self([
            (a.0[0] & !mask) | (b.0[0] & mask),
            (a.0[1] & !mask) | (b.0[1] & mask),
            (a.0[2] & !mask) | (b.0[2] & mask),
            (a.0[3] & !mask) | (b.0[3] & mask),
            (a.0[4] & !mask) | (b.0[4] & mask),
        ])
    }

    /// Serializes this field element canonically into `[0, p - 1]` (little-endian).
    fn to_bytes(self) -> [u8; 32] {
        // Two reduction passes guarantee all limbs are strictly `< 2^51`.
        let r = Self::reduce_limbs(Self::reduce_limbs(self.0).0).0;
        let mut l0 = r[0];
        let mut l1 = r[1];
        let mut l2 = r[2];
        let mut l3 = r[3];
        let mut l4 = r[4];

        // Compute q = 1 iff value >= 2^255 - 19, else 0.
        let mut q = (l0 + 19) >> 51;
        q = (l1 + q) >> 51;
        q = (l2 + q) >> 51;
        q = (l3 + q) >> 51;
        q = (l4 + q) >> 51;

        l0 += 19 * q;
        l1 += l0 >> 51;
        l0 &= MASK51;
        l2 += l1 >> 51;
        l1 &= MASK51;
        l3 += l2 >> 51;
        l2 &= MASK51;
        l4 += l3 >> 51;
        l3 &= MASK51;
        l4 &= MASK51;

        let w0 = l0 | (l1 << 51);
        let w1 = (l1 >> 13) | (l2 << 38);
        let w2 = (l2 >> 26) | (l3 << 25);
        let w3 = (l3 >> 39) | (l4 << 12);

        let mut out = [0u8; 32];
        out[0..8].copy_from_slice(&w0.to_le_bytes());
        out[8..16].copy_from_slice(&w1.to_le_bytes());
        out[16..24].copy_from_slice(&w2.to_le_bytes());
        out[24..32].copy_from_slice(&w3.to_le_bytes());
        out
    }

    /// Decodes a canonical 255-bit little-endian integer (bit 255 must already be cleared),
    /// rejecting any non-canonical encoding `>= p` per RFC 8032 Section 5.1.3.
    fn from_bytes_canonical(bytes: &[u8; 32]) -> Option<Self> {
        if (bytes[31] & 0x80) != 0 {
            return None;
        }
        let w0 = u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]);
        let w1 = u64::from_le_bytes([
            bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
        ]);
        let w2 = u64::from_le_bytes([
            bytes[16], bytes[17], bytes[18], bytes[19], bytes[20], bytes[21], bytes[22], bytes[23],
        ]);
        let w3 = u64::from_le_bytes([
            bytes[24], bytes[25], bytes[26], bytes[27], bytes[28], bytes[29], bytes[30], bytes[31],
        ]);

        let l0 = w0 & MASK51;
        let l1 = ((w0 >> 51) | (w1 << 13)) & MASK51;
        let l2 = ((w1 >> 38) | (w2 << 26)) & MASK51;
        let l3 = ((w2 >> 25) | (w3 << 39)) & MASK51;
        let l4 = (w3 >> 12) & MASK51;

        let fe = Self([l0, l1, l2, l3, l4]);
        // Canonical iff reducing mod p does not alter the byte representation.
        if ct_eq(&fe.to_bytes(), bytes) {
            Some(fe)
        } else {
            None
        }
    }

    #[inline]
    fn eq_ct(self, other: Self) -> bool {
        ct_eq(&self.to_bytes(), &other.to_bytes())
    }
}

// ============================================================================
// Extended Twisted Edwards Curve Point Arithmetic
// ============================================================================

/// Point on the Ed25519 twisted Edwards curve `-x^2 + y^2 = 1 + d*x^2*y^2`
/// represented in extended homogeneous coordinates `(X : Y : Z : T)` where
/// `x = X / Z`, `y = Y / Z`, and `x * y = T / Z`.
#[derive(Clone, Copy, Debug)]
struct EdwardsPoint {
    x: Fe,
    y: Fe,
    z: Fe,
    t: Fe,
}

impl EdwardsPoint {
    const IDENTITY: Self = Self {
        x: Fe::ZERO,
        y: Fe::ONE,
        z: Fe::ONE,
        t: Fe::ZERO,
    };

    fn basepoint() -> Self {
        Self {
            x: Fe::BX,
            y: Fe::BY,
            z: Fe::ONE,
            t: Fe::BX.mul(Fe::BY),
        }
    }

    /// Complete unified addition on `-x^2 + y^2 = 1 + d*x^2*y^2`.
    fn add(&self, other: &Self) -> Self {
        let a = self.y.sub(self.x).mul(other.y.sub(other.x));
        let b = self.y.add(self.x).mul(other.y.add(other.x));
        let c = self.t.mul(Fe::D2).mul(other.t);
        let d = self.z.mul(other.z);
        let d = d.add(d);

        let e = b.sub(a);
        let f = d.sub(c);
        let g = d.add(c);
        let h = b.add(a);

        Self {
            x: e.mul(f),
            y: g.mul(h),
            z: f.mul(g),
            t: e.mul(h),
        }
    }

    /// Dedicated point doubling in extended coordinates.
    fn double(&self) -> Self {
        let a = self.x.square();
        let b = self.y.square();
        let c = self.z.square();
        let c = c.add(c);
        let h = a.add(b);
        let e = h.sub(self.x.add(self.y).square());
        let g = a.sub(b);
        let f = c.add(g);

        Self {
            x: e.mul(f),
            y: g.mul(h),
            z: f.mul(g),
            t: e.mul(h),
        }
    }

    /// Constant-time conditional select: returns `b` if `choice == 1`, else `a`.
    fn ct_select(a: &Self, b: &Self, choice: u64) -> Self {
        Self {
            x: Fe::ct_select(a.x, b.x, choice),
            y: Fe::ct_select(a.y, b.y, choice),
            z: Fe::ct_select(a.z, b.z, choice),
            t: Fe::ct_select(a.t, b.t, choice),
        }
    }

    /// Constant-time scalar multiplication `[scalar] * self` (256-bit little-endian scalar).
    fn scalar_mul(&self, scalar: &[u8; 32]) -> Self {
        let mut acc = Self::IDENTITY;
        let mut cur = *self;
        for &byte in scalar.iter() {
            for bit in 0..8 {
                let take = ((byte >> bit) & 1) as u64;
                let added = acc.add(&cur);
                acc = Self::ct_select(&acc, &added, take);
                cur = cur.double();
            }
        }
        acc
    }

    /// Compresses this point into its canonical 32-byte RFC 8032 representation.
    fn compress(&self) -> [u8; 32] {
        let z_inv = self.z.inv();
        let x = self.x.mul(z_inv);
        let y = self.y.mul(z_inv);
        let mut out = y.to_bytes();
        let x_bytes = x.to_bytes();
        out[31] |= (x_bytes[0] & 1) << 7;
        out
    }

    /// Decompresses a 32-byte RFC 8032 encoded point, strictly rejecting non-canonical
    /// y-coordinates `>= p`, non-square `x^2`, and the invalid `(x = 0, sign = 1)` encoding.
    fn decompress(bytes: &[u8; 32]) -> Option<Self> {
        let x_sign = bytes[31] >> 7;
        let mut y_bytes = *bytes;
        y_bytes[31] &= 0x7f;

        let y = Fe::from_bytes_canonical(&y_bytes)?;
        let y2 = y.square();
        let u = y2.sub(Fe::ONE); // y^2 - 1
        let v = Fe::D.mul(y2).add(Fe::ONE); // d*y^2 + 1

        // Candidate square root x = u * v^3 * (u * v^7)^((p - 5) / 8) mod p
        let v3 = v.square().mul(v);
        let v7 = v3.square().mul(v);
        let mut x = u.mul(v3).mul(u.mul(v7).pow_22523());

        let vx2 = v.mul(x.square());
        if !vx2.eq_ct(u) {
            if vx2.eq_ct(u.neg()) {
                x = x.mul(Fe::SQRT_M1);
            } else {
                return None;
            }
        }

        let x_bytes = x.to_bytes();
        let is_zero = ct_eq(&x_bytes, &[0u8; 32]);
        if is_zero && x_sign == 1 {
            return None;
        }
        if (x_bytes[0] & 1) != x_sign {
            x = x.neg();
        }

        Some(Self {
            x,
            y,
            z: Fe::ONE,
            t: x.mul(y),
        })
    }

    /// Projective equality check: `X1 * Z2 == X2 * Z1` and `Y1 * Z2 == Y2 * Z1`.
    fn eq_projective(&self, other: &Self) -> bool {
        let x1z2 = self.x.mul(other.z);
        let x2z1 = other.x.mul(self.z);
        let y1z2 = self.y.mul(other.z);
        let y2z1 = other.y.mul(self.z);
        x1z2.eq_ct(x2z1) && y1z2.eq_ct(y2z1)
    }

    /// Returns `true` if this point represents the neutral identity `(0 : 1 : 1 : 0)`.
    fn is_identity(&self) -> bool {
        self.x.eq_ct(Fe::ZERO) && self.y.eq_ct(self.z)
    }

    /// Returns `true` if this point lies in the 8-torsion subgroup (`[8]P == IDENTITY`).
    fn is_small_order(&self) -> bool {
        self.double().double().double().is_identity()
    }
}

// ============================================================================
// Scalar Arithmetic Modulo Group Order L
// ============================================================================

/// Ed25519 subgroup order `L = 2^252 + 27742317777372353535851937790883648493`
/// in 4 little-endian `u64` limbs.
const L_LIMBS: [u64; 4] = [
    0x5812_631a_5cf5_d3ed,
    0x14de_f9de_a2f7_9cd6,
    0x0000_0000_0000_0000,
    0x1000_0000_0000_0000,
];

#[inline]
fn bytes_to_u64x4(b: &[u8; 32]) -> [u64; 4] {
    [
        u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
        u64::from_le_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]),
        u64::from_le_bytes([b[16], b[17], b[18], b[19], b[20], b[21], b[22], b[23]]),
        u64::from_le_bytes([b[24], b[25], b[26], b[27], b[28], b[29], b[30], b[31]]),
    ]
}

#[inline]
fn u64x4_to_bytes(w: &[u64; 4]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[0..8].copy_from_slice(&w[0].to_le_bytes());
    out[8..16].copy_from_slice(&w[1].to_le_bytes());
    out[16..24].copy_from_slice(&w[2].to_le_bytes());
    out[24..32].copy_from_slice(&w[3].to_le_bytes());
    out
}

/// Computes `a - L`, returning `(diff, borrow)` where `borrow == 1` iff `a < L`.
#[inline]
fn sub_l(a: [u64; 4]) -> ([u64; 4], u64) {
    let mut diff = [0u64; 4];
    let mut borrow: u64 = 0;
    for i in 0..4 {
        let (d1, b1) = a[i].overflowing_sub(L_LIMBS[i]);
        let (d2, b2) = d1.overflowing_sub(borrow);
        diff[i] = d2;
        borrow = (b1 as u64) | (b2 as u64);
    }
    (diff, borrow)
}

/// Returns `true` iff the 256-bit little-endian scalar `s` is strictly `< L`.
fn scalar_is_canonical(s: &[u8; 32]) -> bool {
    let limbs = bytes_to_u64x4(s);
    let (_, borrow) = sub_l(limbs);
    borrow == 1
}

/// Constant-time reduction of an arbitrary-length little-endian unsigned integer modulo `L`.
fn reduce_le_bytes_mod_l(bytes: &[u8]) -> [u8; 32] {
    let mut rem = [0u64; 4];
    for &byte in bytes.iter().rev() {
        for bit_idx in (0..8).rev() {
            let bit = ((byte >> bit_idx) & 1) as u64;
            // rem < L < 2^253 => (rem << 1) | bit < 2^254 < 2^256 (never overflows 4 limbs).
            let c0 = rem[0] >> 63;
            let c1 = rem[1] >> 63;
            let c2 = rem[2] >> 63;
            rem[0] = (rem[0] << 1) | bit;
            rem[1] = (rem[1] << 1) | c0;
            rem[2] = (rem[2] << 1) | c1;
            rem[3] = (rem[3] << 1) | c2;

            let (diff, borrow) = sub_l(rem);
            // keep rem if borrow == 1 (rem < L), else select diff (rem >= L).
            let keep_mask = 0u64.wrapping_sub(borrow);
            for i in 0..4 {
                rem[i] = (rem[i] & keep_mask) | (diff[i] & !keep_mask);
            }
        }
    }
    u64x4_to_bytes(&rem)
}

/// Computes `(r + k * a) mod L` where `r`, `k`, `a` are 32-byte little-endian scalars.
fn scalar_mul_add_mod_l(k: &[u8; 32], a: &[u8; 32], r: &[u8; 32]) -> [u8; 32] {
    let kw = bytes_to_u64x4(k);
    let aw = bytes_to_u64x4(a);
    let rw = bytes_to_u64x4(r);

    let mut acc = [0u64; 9];
    for i in 0..4 {
        let mut carry: u128 = 0;
        for j in 0..4 {
            let prod = (kw[i] as u128) * (aw[j] as u128) + (acc[i + j] as u128) + carry;
            acc[i + j] = prod as u64;
            carry = prod >> 64;
        }
        let mut idx = i + 4;
        while carry > 0 {
            let sum = (acc[idx] as u128) + carry;
            acc[idx] = sum as u64;
            carry = sum >> 64;
            idx += 1;
        }
    }

    // Add `r` into the low 4 limbs with carry propagation.
    let mut carry: u128 = 0;
    for i in 0..4 {
        let sum = (acc[i] as u128) + (rw[i] as u128) + carry;
        acc[i] = sum as u64;
        carry = sum >> 64;
    }
    let mut idx = 4;
    while carry > 0 && idx < acc.len() {
        let sum = (acc[idx] as u128) + carry;
        acc[idx] = sum as u64;
        carry = sum >> 64;
        idx += 1;
    }

    let mut wide = [0u8; 72];
    for (i, &w) in acc.iter().enumerate() {
        wide[i * 8..i * 8 + 8].copy_from_slice(&w.to_le_bytes());
    }
    reduce_le_bytes_mod_l(&wide)
}

/// Expands a 32-byte Ed25519 seed into `(clamped_scalar_a, nonce_prefix)`.
fn expand_seed(seed: &[u8; SEED_LEN]) -> ([u8; 32], [u8; 32]) {
    let mut h = Sha512::new();
    h.update(seed);
    let digest = h.finalize();

    let mut a = [0u8; 32];
    a.copy_from_slice(&digest[0..32]);
    a[0] &= 248;
    a[31] &= 63;
    a[31] |= 64;

    let mut prefix = [0u8; 32];
    prefix.copy_from_slice(&digest[32..64]);
    (a, prefix)
}

// ============================================================================
// Public Ed25519 API
// ============================================================================

/// Derives the 32-byte Ed25519 public key from a 32-byte secret `seed` (RFC 8032).
pub fn public_key_from_seed(seed: &[u8; SEED_LEN]) -> [u8; PUBLIC_KEY_LEN] {
    let (a, _) = expand_seed(seed);
    EdwardsPoint::basepoint().scalar_mul(&a).compress()
}

/// Signs `message` with a 32-byte Ed25519 secret `seed` (RFC 8032 Section 5.1.6).
///
/// Returns `(public_key, signature)`.
pub fn sign(seed: &[u8; SEED_LEN], message: &[u8]) -> ([u8; PUBLIC_KEY_LEN], [u8; SIGNATURE_LEN]) {
    let (a, prefix) = expand_seed(seed);
    let base = EdwardsPoint::basepoint();
    let public_key = base.scalar_mul(&a).compress();

    // r = SHA-512(prefix || message) mod L
    let mut r_hasher = Sha512::new();
    r_hasher.update(&prefix);
    r_hasher.update(message);
    let r = reduce_le_bytes_mod_l(&r_hasher.finalize());

    // R = [r] B
    let r_bytes = base.scalar_mul(&r).compress();

    // k = SHA-512(R || A || message) mod L
    let mut k_hasher = Sha512::new();
    k_hasher.update(&r_bytes);
    k_hasher.update(&public_key);
    k_hasher.update(message);
    let k = reduce_le_bytes_mod_l(&k_hasher.finalize());

    // S = (r + k * a) mod L
    let s_bytes = scalar_mul_add_mod_l(&k, &a, &r);

    let mut signature = [0u8; SIGNATURE_LEN];
    signature[0..32].copy_from_slice(&r_bytes);
    signature[32..64].copy_from_slice(&s_bytes);
    (public_key, signature)
}

/// Verifies an Ed25519 `signature` over `message` under `public_key` (RFC 8032 Section 5.1.7).
///
/// Strictly enforces:
/// - Canonical scalar `S < L` (rejects malleable signatures)
/// - Valid canonical curve points for both `public_key` (`A`) and `R`
/// - Non-small-order public key (`[8]A != O`, rejecting trivial torsion forgeries)
/// - Exact curve equation `[S]B == R + [k]A`
pub fn verify(
    public_key: &[u8; PUBLIC_KEY_LEN],
    message: &[u8],
    signature: &[u8; SIGNATURE_LEN],
) -> bool {
    let mut r_bytes = [0u8; 32];
    let mut s_bytes = [0u8; 32];
    r_bytes.copy_from_slice(&signature[0..32]);
    s_bytes.copy_from_slice(&signature[32..64]);

    if !scalar_is_canonical(&s_bytes) {
        return false;
    }

    let Some(point_a) = EdwardsPoint::decompress(public_key) else {
        return false;
    };
    if point_a.is_small_order() {
        return false;
    }
    let Some(point_r) = EdwardsPoint::decompress(&r_bytes) else {
        return false;
    };

    let mut k_hasher = Sha512::new();
    k_hasher.update(&r_bytes);
    k_hasher.update(public_key);
    k_hasher.update(message);
    let k = reduce_le_bytes_mod_l(&k_hasher.finalize());

    let lhs = EdwardsPoint::basepoint().scalar_mul(&s_bytes);
    let rhs = point_r.add(&point_a.scalar_mul(&k));
    lhs.eq_projective(&rhs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sha::{from_hex, from_hex_fixed, to_hex_lower};

    #[test]
    fn rfc8032_section_7_1_test_vector_1_empty_message() {
        let seed: [u8; 32] =
            from_hex_fixed("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
                .unwrap();
        let expected_pk = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
        let expected_sig = "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
                            5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b";

        let (pk, sig) = sign(&seed, b"");
        assert_eq!(to_hex_lower(&pk), expected_pk);
        assert_eq!(to_hex_lower(&sig), expected_sig);
        assert!(verify(&pk, b"", &sig));
    }

    #[test]
    fn rfc8032_section_7_1_test_vector_2_one_byte_message() {
        let seed: [u8; 32] =
            from_hex_fixed("4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb")
                .unwrap();
        let msg = from_hex("72").unwrap();
        let expected_pk = "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c";
        let expected_sig = "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da\
                            085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00";

        let (pk, sig) = sign(&seed, &msg);
        assert_eq!(to_hex_lower(&pk), expected_pk);
        assert_eq!(to_hex_lower(&sig), expected_sig);
        assert!(verify(&pk, &msg, &sig));
    }

    #[test]
    fn rfc8032_section_7_1_test_vector_3_two_byte_message() {
        let seed: [u8; 32] =
            from_hex_fixed("c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7")
                .unwrap();
        let msg = from_hex("af82").unwrap();
        let expected_pk = "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025";
        let expected_sig = "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac\
                            18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a";

        let (pk, sig) = sign(&seed, &msg);
        assert_eq!(to_hex_lower(&pk), expected_pk);
        assert_eq!(to_hex_lower(&sig), expected_sig);
        assert!(verify(&pk, &msg, &sig));
    }

    #[test]
    fn tampered_message_signature_and_pubkey_are_rejected() {
        let msg = b"Astralis OS v1.1.0 signed release manifest";
        let (pk, sig) = dev_signing::dev_sign(msg);
        assert_eq!(pk, ASTRALIS_UPDATE_PUBKEY);
        assert!(verify(&ASTRALIS_UPDATE_PUBKEY, msg, &sig));

        // Flip 1 bit in message
        let mut bad_msg = msg.to_vec();
        bad_msg[10] ^= 0x01;
        assert!(!verify(&pk, &bad_msg, &sig));

        // Flip 1 bit in R half of signature
        let mut bad_sig_r = sig;
        bad_sig_r[0] ^= 0x80;
        assert!(!verify(&pk, msg, &bad_sig_r));

        // Flip 1 bit in S half of signature
        let mut bad_sig_s = sig;
        bad_sig_s[63] ^= 0x01;
        assert!(!verify(&pk, msg, &bad_sig_s));

        // Wrong public key
        let mut wrong_pk = pk;
        wrong_pk[0] ^= 0x01;
        assert!(!verify(&wrong_pk, msg, &sig));

        // Non-canonical S >= L (specifically S = L)
        let mut malleable_sig = sig;
        malleable_sig[32..64].copy_from_slice(&u64x4_to_bytes(&L_LIMBS));
        assert!(!verify(&pk, msg, &malleable_sig));
    }

    #[test]
    fn non_canonical_point_encodings_are_rejected() {
        // y = p (2^255 - 19) is non-canonical and must fail decompression
        let mut y_eq_p = [0xffu8; 32];
        y_eq_p[0] = 0xed;
        y_eq_p[31] = 0x7f;
        assert!(EdwardsPoint::decompress(&y_eq_p).is_none());

        // (x = 0, sign = 1) at y = 1 must be rejected per RFC 8032 Section 5.1.3
        let mut neg_zero_x = [0u8; 32];
        neg_zero_x[0] = 1;
        neg_zero_x[31] = 0x80;
        assert!(EdwardsPoint::decompress(&neg_zero_x).is_none());

        // Valid identity point (x = 0, sign = 0, y = 1) decompresses cleanly
        let mut id_bytes = [0u8; 32];
        id_bytes[0] = 1;
        let id = EdwardsPoint::decompress(&id_bytes).expect("identity should decompress");
        assert_eq!(id.compress(), id_bytes);
    }

    #[test]
    fn rfc8032_section_7_1_test_vector_sha_abc() {
        let seed: [u8; 32] =
            from_hex_fixed("833fe62409237b9d62ec77587520911e9a759cec1d19755b7da901b96dca3d42")
                .unwrap();
        let msg = crate::sha::sha512(b"abc");
        let expected_pk = "ec172b93ad5e563bf4932c70e1245034c35467ef2efd4d64ebf819683467e2bf";
        let expected_sig = "dc2a4459e7369633a52b1bf277839a00201009a3efbf3ecb69bea2186c26b589\
                            09351fc9ac90b3ecfdfbc7c66431e0303dca179c138ac17ad9bef1177331a704";

        let (pk, sig) = sign(&seed, &msg);
        assert_eq!(to_hex_lower(&pk), expected_pk);
        assert_eq!(to_hex_lower(&sig), expected_sig);
        assert!(verify(&pk, &msg, &sig));
    }

    #[test]
    fn small_order_public_key_is_rejected() {
        // Identity point (y = 1, x = 0) with R = identity and S = 0 would satisfy
        // [0]B == O + [k]O unless small-order public keys are rejected.
        let mut identity_pk = [0u8; 32];
        identity_pk[0] = 1;
        let mut forged_sig = [0u8; 64];
        forged_sig[0] = 1; // R = identity, S = 0
        assert!(!verify(&identity_pk, b"any message", &forged_sig));
    }

    #[test]
    fn embedded_astralis_pubkey_matches_dev_signing_seed() {
        assert_eq!(dev_signing::dev_public_key(), ASTRALIS_UPDATE_PUBKEY);
    }
}
