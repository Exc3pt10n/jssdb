//! What the strategies of stage 1 would have cost, computed from measured times.
//! The definitions are those of `docs/experiments/joint-choice.md`.

use std::collections::BTreeMap;

/// Measured on one layout. All times are in milliseconds.
#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub name: String,
    /// Converting the start layout into this one.
    pub build: f64,
    /// Per query and kernel: compiling, and one run.
    pub times: Vec<BTreeMap<usize, (f64, f64)>>,
}

/// A layout, the kernel of each query, and what all of it costs.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub layout: usize,
    pub kernels: Vec<usize>,
    pub cost: f64,
}

/// The kernel that runs every query on every layout.
pub const DEFAULT: usize = 0;

pub struct Problem<'a> {
    /// The first is the start layout.
    pub layouts: &'a [Layout],
    /// Queries that count.
    pub queries: &'a [usize],
    pub passes: f64,
}

impl Problem<'_> {
    fn query(&self, layout: usize, q: usize, kernel: usize) -> Option<f64> {
        let (compile, run) = self.layouts[layout].times[q].get(&kernel)?;
        Some(compile + self.passes * run)
    }

    fn plan(&self, layout: usize, kernels: Vec<usize>) -> Plan {
        let run = |(q, k): (&usize, &usize)| self.query(layout, *q, *k).expect("kernels were chosen for this layout");
        let cost = self.layouts[layout].build + self.queries.iter().zip(&kernels).map(run).sum::<f64>();
        Plan { layout, kernels, cost }
    }

    pub fn start(&self) -> Plan {
        self.plan(0, vec![DEFAULT; self.queries.len()])
    }

    /// The fastest kernel of every query on one layout.
    fn best_kernels(&self, layout: usize) -> Plan {
        let best = |q: &usize| {
            let kernels = self.layouts[layout].times[*q].keys().copied();
            let cost = |k: usize| self.query(layout, *q, k).expect("listed");
            kernels.min_by(|a, b| cost(*a).total_cmp(&cost(*b))).expect("the default kernel runs everything")
        };
        self.plan(layout, self.queries.iter().map(best).collect())
    }

    /// The cheapest layout for given kernels. Where one of them cannot run, the default does.
    fn best_layout(&self, kernels: &[usize]) -> Plan {
        let on = |l: usize| {
            let usable = |(q, k): (&usize, &usize)| {
                if self.layouts[l].times[*q].contains_key(k) { *k } else { DEFAULT }
            };
            self.plan(l, self.queries.iter().zip(kernels).map(usable).collect())
        };
        cheapest((0..self.layouts.len()).map(on))
    }

    pub fn joint(&self) -> Plan {
        cheapest((0..self.layouts.len()).map(|l| self.best_kernels(l)))
    }

    /// The cheapest outcome of choosing one thing at a time, and its name.
    pub fn separate(&self) -> (&'static str, Plan) {
        let start = self.start();
        let layout_only = self.best_layout(&start.kernels);
        let code_only = self.best_kernels(0);
        let in_turn = |first: &Plan| {
            let mut plan = first.clone();
            loop {
                let next = self.best_layout(&self.best_kernels(plan.layout).kernels);
                let next = self.best_kernels(next.layout);
                // Every step looks at the other choice as it is, so the cost never rises.
                if next.cost >= plan.cost {
                    return plan;
                }
                plan = next;
            }
        };
        let options = [
            ("layout first, then in turn", in_turn(&layout_only)),
            ("kernels first, then in turn", in_turn(&code_only)),
            ("layout only", layout_only),
            ("kernels only", code_only),
            ("start", start),
        ];
        let least = |a: &(_, Plan), b: &(_, Plan)| a.1.cost.total_cmp(&b.1.cost);
        options.into_iter().min_by(least).expect("not empty")
    }

    /// Cost of one query in a plan, without the conversion.
    pub fn share(&self, plan: &Plan, i: usize) -> f64 {
        self.query(plan.layout, self.queries[i], plan.kernels[i]).expect("part of a plan")
    }
}

fn cheapest(plans: impl Iterator<Item = Plan>) -> Plan {
    plans.min_by(|a, b| a.cost.total_cmp(&b.cost)).expect("there is a start layout")
}

/// Joint against separate for one number of passes.
pub struct Verdict {
    pub start: Plan,
    pub separate: (&'static str, Plan),
    pub joint: Plan,
    /// Part of the separate cost that joint saves.
    pub gain: f64,
    /// The query that gains most, and the gain if it did not exist.
    pub top_query: usize,
    pub gain_without: f64,
}

pub fn judge(layouts: &[Layout], queries: usize, passes: f64) -> Verdict {
    let gain = |queries: &[usize]| {
        let p = Problem { layouts, queries, passes };
        let (separate, joint) = (p.separate(), p.joint());
        let gain = 1.0 - joint.cost / separate.1.cost;
        (separate, joint, gain)
    };
    let all: Vec<usize> = (0..queries).collect();
    let (separate, joint, total) = gain(&all);
    let p = Problem { layouts, queries: &all, passes };
    let saved = |i: usize| p.share(&separate.1, i) - p.share(&joint, i);
    let top_query = (0..queries).max_by(|a, b| saved(*a).total_cmp(&saved(*b))).expect("there are queries");
    let rest: Vec<usize> = all.iter().copied().filter(|q| *q != top_query).collect();
    let gain_without = if rest.is_empty() { 0.0 } else { gain(&rest).2 };
    Verdict { start: p.start(), separate, joint, gain: total, top_query, gain_without }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(build: f64, times: &[&[(usize, f64)]]) -> Layout {
        let times = times.iter().map(|q| q.iter().map(|(k, t)| (*k, (0.0, *t))).collect()).collect();
        Layout { name: String::new(), build, times }
    }

    #[test]
    fn joint_finds_a_pair_that_neither_step_reaches() {
        // Kernel 1 needs layout 1, and layout 1 is worse without kernel 1.
        let layouts = [layout(0.0, &[&[(0, 10.0)]]), layout(50.0, &[&[(0, 11.0), (1, 2.0)]])];
        let v = judge(&layouts, 1, 100.0);
        assert_eq!((v.separate.1.cost, v.joint.cost), (1000.0, 250.0));
        assert_eq!((v.joint.layout, v.joint.kernels.as_slice()), (1, &[1][..]));
        assert!((v.gain - 0.75).abs() < 1e-12);
        // Two passes do not repay the conversion.
        assert_eq!(judge(&layouts, 1, 2.0).gain, 0.0);
    }

    #[test]
    fn separate_gets_every_step_it_can_justify() {
        // Layout 1 already helps the default kernel, which opens the way to kernel 1.
        let layouts = [layout(0.0, &[&[(0, 10.0)]]), layout(50.0, &[&[(0, 9.0), (1, 2.0)]])];
        let v = judge(&layouts, 1, 100.0);
        assert_eq!((v.gain, v.separate.1.cost), (0.0, 250.0));
        // Kernel 1 is not worth it at once, but makes layout 1 attractive.
        let layouts = [layout(0.0, &[&[(0, 10.0), (1, 9.9)]]), layout(50.0, &[&[(0, 11.0), (1, 2.0)]])];
        assert_eq!(judge(&layouts, 1, 100.0).gain, 0.0);
    }

    #[test]
    fn leaving_out_the_top_query_chooses_again() {
        let layouts = [
            layout(0.0, &[&[(0, 10.0)], &[(0, 1.0)]]),
            layout(0.0, &[&[(0, 11.0), (1, 2.0)], &[(0, 2.0)]]),
        ];
        let v = judge(&layouts, 2, 1.0);
        assert_eq!((v.top_query, v.gain_without), (0, 0.0));
        assert!(v.gain > 0.6);
    }

    #[test]
    fn joint_is_never_worse_than_separate() {
        let mut x = 1u64;
        let mut next = || {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) as f64 / 2f64.powi(31)
        };
        for _ in 0..500 {
            let mut one = |build: f64| {
                let mut times = vec![BTreeMap::new(); 4];
                for q in &mut times {
                    q.insert(0, (0.0, next()));
                    (1..4).filter(|_| next() < 0.5).collect::<Vec<_>>().into_iter().for_each(|k| {
                        q.insert(k, (next(), next()));
                    });
                }
                Layout { name: String::new(), build: build * next(), times }
            };
            let layouts = [one(0.0), one(5.0), one(5.0), one(5.0)];
            let v = judge(&layouts, 4, 10.0);
            assert!(v.gain >= 0.0 && v.separate.1.cost <= v.start.cost);
        }
    }
}
