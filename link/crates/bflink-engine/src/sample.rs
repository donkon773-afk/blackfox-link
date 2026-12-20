//! Выбор следующего токена по логитам.

/// Значения по умолчанию те же, что у llama-server.
#[derive(Debug, Clone, Copy)]
pub struct Params {
    pub temperature: f32,
    pub top_k: usize,
    pub top_p: f32,
    pub min_p: f32,
    /// Штраф за уже выданные токены; 1 — выключен.
    pub repeat_penalty: f32,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            temperature: 0.8,
            top_k: 40,
            top_p: 0.95,
            min_p: 0.05,
            repeat_penalty: 1.0,
        }
    }
}

pub struct Sampler {
    state: u64,
}

impl Sampler {
    pub fn new(seed: u64) -> Self {
        Self {
            // xorshift не работает с нулём
            state: seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1,
        }
    }

    /// Равномерно в `[0, 1)`.
    fn uniform(&mut self) -> f32 {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 7;
        self.state ^= self.state << 17;
        (self.state >> 40) as f32 / (1u64 << 24) as f32
    }

    /// `recent` — последние выданные токены (для штрафа за повторы).
    pub fn next(&mut self, logits: &mut [f32], params: &Params, recent: &[u32]) -> u32 {
        if params.repeat_penalty != 1.0 {
            let mut seen = recent.to_vec();
            seen.sort_unstable();
            seen.dedup();
            for t in seen {
                if let Some(l) = logits.get_mut(t as usize) {
                    *l = if *l > 0.0 {
                        *l / params.repeat_penalty
                    } else {
                        *l * params.repeat_penalty
                    };
                }
            }
        }
        if params.temperature <= 0.0 {
            return crate::argmax(logits);
        }
        let keep = if params.top_k == 0 {
            logits.len()
        } else {
            params.top_k.min(logits.len())
        };
        let by_logit = |a: &(u32, f32), b: &(u32, f32)| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0));
        // один проход по словарю: копим кандидатов и время от времени отрезаем лишних,
        // `floor` — худший из оставленных, всё ниже него не нужно
        let mut best: Vec<(u32, f32)> =
            Vec::with_capacity(keep.saturating_mul(2).min(logits.len()));
        let mut floor = f32::NEG_INFINITY;
        for (token, &logit) in (0..).zip(logits.iter()) {
            if logit < floor {
                continue;
            }
            best.push((token, logit));
            if best.len() >= keep.saturating_mul(2) {
                best.select_nth_unstable_by(keep - 1, by_logit);
                best.truncate(keep);
                floor = best[keep - 1].1;
            }
        }
        if keep < best.len() {
            best.select_nth_unstable_by(keep, by_logit);
            best.truncate(keep);
        }
        best.sort_by(by_logit);
        let top = best[0].1;
        // вероятности после температуры, по убыванию
        for (_, v) in &mut best {
            *v = ((*v - top) / params.temperature).exp();
        }
        let total: f32 = best.iter().map(|(_, p)| p).sum();
        let mut sum = 0.0;
        let nucleus = best
            .iter()
            .position(|(_, p)| {
                sum += p / total;
                sum >= params.top_p
            })
            .map_or(best.len(), |i| i + 1);
        best.truncate(nucleus);
        // доля от самого вероятного, у него `p == 1`
        best.retain(|&(_, p)| p >= params.min_p);
        let total: f32 = best.iter().map(|(_, p)| p).sum();
        let mut left = self.uniform() * total;
        for &(t, p) in &best {
            left -= p;
            if left <= 0.0 {
                return t;
            }
        }
        best.last().map_or(0, |&(t, _)| t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draw(params: Params, logits: &[f32], recent: &[u32]) -> Vec<usize> {
        let mut sampler = Sampler::new(7);
        let mut counts = vec![0; logits.len()];
        for _ in 0..2000 {
            counts[sampler.next(&mut logits.to_vec(), &params, recent) as usize] += 1;
        }
        counts
    }

    #[test]
    fn filters_limit_the_choice() {
        let logits = [2.0, 1.9, -8.0, 1.0];
        let greedy = Params {
            temperature: 0.0,
            ..Params::default()
        };
        assert_eq!(draw(greedy, &logits, &[]), [2000, 0, 0, 0]);
        let two = Params {
            top_k: 2,
            ..Params::default()
        };
        let counts = draw(two, &logits, &[]);
        assert!(counts[0] > 800 && counts[1] > 800 && counts[2] + counts[3] == 0);
        // почти невозможный токен отсекается
        assert_eq!(draw(Params::default(), &logits, &[])[2], 0);
        let penalty = Params {
            temperature: 0.0,
            repeat_penalty: 2.0,
            ..Params::default()
        };
        assert_eq!(draw(penalty, &logits, &[0])[1], 2000);
    }

    #[test]
    fn one_pass_matches_full_sort() {
        // много равных значений, чтобы проверить и порядок при равенстве
        let logits: Vec<f32> = (0..5000u32)
            .map(|i| (i * 7919 % 97) as f32 / 10.0)
            .collect();
        for top_k in [1, 3, 40, 0] {
            let params = Params {
                temperature: 1.0,
                top_k,
                top_p: 1.0,
                min_p: 0.0,
                repeat_penalty: 1.0,
            };
            let mut order: Vec<usize> = (0..logits.len()).collect();
            order.sort_by(|&a, &b| logits[b].total_cmp(&logits[a]).then(a.cmp(&b)));
            order.truncate(if top_k == 0 { logits.len() } else { top_k });
            for seed in 0..20 {
                // тот же жребий по эталонному списку кандидатов
                let mut sampler = Sampler::new(seed);
                let top = logits[order[0]];
                let weights: Vec<f32> = order.iter().map(|&i| (logits[i] - top).exp()).collect();
                let mut left = Sampler::new(seed).uniform() * weights.iter().sum::<f32>();
                let want = order.iter().zip(&weights).find(|(_, w)| {
                    left -= **w;
                    left <= 0.0
                });
                let got = sampler.next(&mut logits.clone(), &params, &[]);
                assert_eq!(got as usize, *want.unwrap().0, "top_k {top_k}, seed {seed}");
            }
        }
    }
}
