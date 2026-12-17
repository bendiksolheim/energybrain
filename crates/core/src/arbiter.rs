//! Combines one thermostat's proposals into a decision.
//!
//! `Base` (required; without it the thermostat is left alone) → plus the sum of `Adjust` → at
//! most the lowest `Cap` → replaced by `Override`.

use crate::policy::{Proposal, ProposalKind, Reason};
use crate::units::{Celsius, CelsiusDelta};

/// The setpoint a thermostat should have, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    /// Target setpoint.
    pub value: Celsius,
    /// Every contributing reason, in proposal order.
    pub reasons: Vec<Reason>,
}

/// Decides one thermostat's setpoint from the proposals addressed to it.
pub fn arbitrate<'a>(proposals: impl IntoIterator<Item = &'a Proposal>) -> Option<Decision> {
    let mut base = None;
    let mut adjust = CelsiusDelta::ZERO;
    let mut cap: Option<Celsius> = None;
    let mut over = None;
    let mut reasons = Vec::new();
    for p in proposals {
        match p.kind {
            ProposalKind::Base(v) => base = Some(v),
            ProposalKind::Adjust(d) => adjust += d,
            ProposalKind::Cap(c) => cap = Some(cap.map_or(c, |x| x.min(c))),
            ProposalKind::Override(v) => over = Some(v),
        }
        reasons.push(p.reason.clone());
    }
    let wanted = base? + adjust;
    let capped = cap.map_or(wanted, |c| wanted.min(c));
    Some(Decision {
        value: over.unwrap_or(capped),
        reasons,
    })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::policy::PolicyName;

    fn p(kind: ProposalKind) -> Proposal {
        Proposal {
            zone: crate::ids::DeviceId::new("bathroom").unwrap(),
            kind,
            reason: Reason {
                policy: PolicyName::UserSetpointBase,
                detail: String::new(),
            },
        }
    }

    fn c(v: f64) -> Celsius {
        Celsius::new(v)
    }

    #[test]
    fn no_base_no_decision() {
        assert_eq!(arbitrate(&[p(ProposalKind::Cap(c(18.0)))]), None);
    }

    #[test]
    fn base_adjust_cap_override() {
        let d = arbitrate(&[p(ProposalKind::Base(c(22.0)))]).unwrap();
        assert_eq!(d.value, c(22.0));
        assert_eq!(d.reasons.len(), 1);

        let adjusted = [
            p(ProposalKind::Base(c(22.0))),
            p(ProposalKind::Adjust(CelsiusDelta::new(1.0))),
            p(ProposalKind::Adjust(CelsiusDelta::new(-0.5))),
        ];
        assert_eq!(arbitrate(&adjusted).unwrap().value, c(22.5));

        let capped = [
            p(ProposalKind::Cap(c(20.0))),
            p(ProposalKind::Base(c(22.0))),
            p(ProposalKind::Cap(c(18.0))),
        ];
        let d = arbitrate(&capped).unwrap();
        assert_eq!(d.value, c(18.0), "lowest cap wins");
        assert_eq!(d.reasons.len(), 3);

        let cap_above_base = [
            p(ProposalKind::Base(c(22.0))),
            p(ProposalKind::Cap(c(25.0))),
        ];
        assert_eq!(arbitrate(&cap_above_base).unwrap().value, c(22.0));

        let overridden = [
            p(ProposalKind::Base(c(22.0))),
            p(ProposalKind::Cap(c(18.0))),
            p(ProposalKind::Override(c(24.0))),
        ];
        assert_eq!(arbitrate(&overridden).unwrap().value, c(24.0));

        let above_any_cap = [
            p(ProposalKind::Base(c(22.0))),
            p(ProposalKind::Override(c(50.0))),
        ];
        assert_eq!(arbitrate(&above_any_cap).unwrap().value, c(50.0));
    }

    fn kind() -> impl Strategy<Value = ProposalKind> {
        prop_oneof![
            (-10.0f64..50.0).prop_map(|v| ProposalKind::Base(Celsius::new(v))),
            (-10.0f64..10.0).prop_map(|v| ProposalKind::Adjust(CelsiusDelta::new(v))),
            (-10.0f64..50.0).prop_map(|v| ProposalKind::Cap(Celsius::new(v))),
            (-10.0f64..50.0).prop_map(|v| ProposalKind::Override(Celsius::new(v))),
        ]
    }

    proptest! {
        #[test]
        /// Without an override, the decision is never above a cap; with one, it is the last.
        fn caps_hold_unless_overridden(kinds in prop::collection::vec(kind(), 0..8)) {
            let proposals: Vec<_> = kinds.into_iter().map(p).collect();
            if let Some(d) = arbitrate(&proposals) {
                let mut over = None;
                let mut cap: Option<Celsius> = None;
                for q in &proposals {
                    match q.kind {
                        ProposalKind::Override(v) => over = Some(v),
                        ProposalKind::Cap(c) => cap = Some(cap.map_or(c, |x| x.min(c))),
                        ProposalKind::Base(_) | ProposalKind::Adjust(_) => {}
                    }
                }
                match over {
                    Some(v) => prop_assert_eq!(d.value, v),
                    None => prop_assert!(cap.is_none_or(|c| d.value <= c)),
                }
                prop_assert_eq!(d.reasons.len(), proposals.len());
            }
        }
    }
}
