//! Combine all endpoints in a batch. Network latency takes precedence over local seeks.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Drive {
    Ssd,
    Unknown,
    Hdd,
    Network,
}

impl Drive {
    pub(crate) fn workers(self, cpus: usize) -> usize {
        match self {
            Self::Network => 4,
            Self::Hdd => 1,
            Self::Ssd => cpus.clamp(4, 12),
            Self::Unknown => cpus.clamp(2, 8),
        }
    }
}

#[test]
fn workers_follow_the_slowest_local_drive_or_network() {
    use Drive::*;
    assert_eq!(Ssd.max(Hdd).workers(8), 1);
    assert_eq!(Hdd.max(Unknown).workers(12), 1);
    assert_eq!(Network.max(Hdd).workers(1), 4);
    assert_eq!(Ssd.max(Network).workers(16), 4);
    assert_eq!(Ssd.max(Ssd).workers(2), 4);
    assert_eq!(Ssd.workers(7), 7);
    assert_eq!(Ssd.workers(64), 12);
    assert_eq!(Unknown.max(Ssd).workers(16), 8);
}
