use chrono::NaiveDate;
use serde_json::{Value, json};

const N: usize = 624;

pub(super) struct Random {
    state: [u32; N],
    index: usize,
}

impl Random {
    pub(super) fn new(seed: u32) -> Self {
        let mut state = [0u32; N];
        state[0] = 19650218;
        for i in 1..N {
            let x = state[i - 1];
            state[i] = 1812433253u32
                .wrapping_mul(x ^ (x >> 30))
                .wrapping_add(i as u32);
        }
        let mut i = 1;
        for (count, factor) in [(N, 1664525u32), (N - 1, 1566083941)] {
            for _ in 0..count {
                let x = state[i - 1];
                let y = state[i] ^ factor.wrapping_mul(x ^ (x >> 30));
                state[i] = if count == N {
                    y.wrapping_add(seed)
                } else {
                    y.wrapping_sub(i as u32)
                };
                i += 1;
                if i == N {
                    state[0] = state[N - 1];
                    i = 1;
                }
            }
        }
        state[0] = 1 << 31;
        Self { state, index: N }
    }

    pub(super) fn next(&mut self) -> u32 {
        if self.index == N {
            for i in 0..N {
                let y = (self.state[i] & 0x80000000) | (self.state[(i + 1) % N] & 0x7fffffff);
                self.state[i] =
                    self.state[(i + 397) % N] ^ (y >> 1) ^ if y & 1 == 1 { 0x9908b0df } else { 0 };
            }
            self.index = 0;
        }
        let mut y = self.state[self.index];
        self.index += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c5680;
        y ^= (y << 15) & 0xefc60000;
        y ^ (y >> 18)
    }

    pub(super) fn random(&mut self) -> f64 {
        let a = self.next() >> 5;
        let b = self.next() >> 6;
        (f64::from(a) * 67108864.0 + f64::from(b)) / 9007199254740992.0
    }

    pub(super) fn below(&mut self, n: u32) -> u32 {
        loop {
            let value = self.next() >> n.leading_zeros();
            if value < n {
                return value;
            }
        }
    }
}

pub(super) const CLINICS: [&str; 3] = ["CLINIC-A", "CLINIC-B", "CLINIC-C"];

pub(super) fn slots(seed: u32, days: u32) -> Vec<Value> {
    let mut rng = Random::new(seed);
    let mut rows = Vec::with_capacity(days as usize * 96);
    let specialties = [
        "General medicine",
        "Cardiology",
        "Dermatology",
        "Ophthalmology",
    ];
    for day in 0..days {
        let date = NaiveDate::from_yo_opt(2026 + (day / 365) as i32, day % 365 + 1)
            .unwrap()
            .to_string();
        let base = if (day + 3) % 7 < 5 { 0.80 } else { 0.52 };
        for (c, clinic) in CLINICS.iter().enumerate() {
            for (s, specialty) in specialties.iter().enumerate() {
                for slot in 0..8 {
                    let scheduled = rng.random() < base - c as f64 * 0.025 + s as f64 * 0.01;
                    let mut status = "available";
                    let mut wait = None;
                    let mut revenue = 0;
                    if scheduled {
                        let cancellation = 0.065
                            + s as f64 * 0.01
                            + if c == 2 {
                                0.12 * f64::from(day.min(89)) / 89.0
                            } else {
                                0.0
                            };
                        let outcome = rng.random();
                        status = if outcome < cancellation {
                            "cancelled"
                        } else if outcome < cancellation + 0.055 {
                            "no_show"
                        } else {
                            "attended"
                        };
                        wait = Some(
                            1 + rng.below(18)
                                + c as u32 * 3
                                + s as u32 * 2
                                + if c == 2 { day.min(89) / 21 } else { 0 },
                        );
                        if status == "attended" {
                            revenue = 25000 + s as u32 * 12000 + rng.below(6) * 1000;
                        }
                    }
                    rows.push(json!([
                        format!("S-{day:03}-{c}-{s}-{slot}"),
                        date,
                        clinic,
                        specialty,
                        status,
                        1,
                        u8::from(scheduled),
                        u8::from(status == "attended"),
                        u8::from(status == "cancelled"),
                        u8::from(status == "no_show"),
                        wait,
                        revenue
                    ]));
                }
            }
        }
    }
    rows
}
