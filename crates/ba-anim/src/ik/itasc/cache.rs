//! One `iTaSC::Cache` channel: values keyed by time in milliseconds. Writing
//! at a time drops every later item.

#[derive(Debug, Default)]
pub(super) struct Channel {
    /// The item of time zero, which outlives truncation.
    initial: Option<Vec<f64>>,
    items: Vec<(u32, Vec<f64>)>,
}

impl Channel {
    pub fn add(&mut self, time: u32, data: &[f64]) {
        if time == 0 {
            self.items.clear();
            self.initial = Some(data.to_vec());
            return;
        }
        self.items.truncate(self.items.partition_point(|item| item.0 < time));
        self.items.push((time, data.to_vec()));
    }

    /// The last item strictly before `time`, with its time.
    pub fn previous(&self, time: u32) -> Option<(u32, &[f64])> {
        if time == 0 {
            return None;
        }
        match self.items.partition_point(|item| item.0 < time) {
            0 => self.initial.as_deref().map(|data| (0, data)),
            n => Some((self.items[n - 1].0, &self.items[n - 1].1)),
        }
    }

    /// `addCacheVectorIfDifferent`: an item of the same time that is within
    /// `threshold` is updated in place and keeps the later items.
    pub fn add_if_different(&mut self, time: u32, data: &[f64], threshold: f64) {
        let current = match (time, &mut self.initial) {
            (0, Some(initial)) => Some(initial),
            _ => {
                let at = self.items.partition_point(|item| item.0 < time);
                self.items.get_mut(at).filter(|item| item.0 == time).map(|item| &mut item.1)
            }
        };
        if let Some(current) = current
            && current.len() == data.len()
            && current.iter().zip(data).all(|(a, b)| (b - a).abs() <= threshold)
        {
            current.copy_from_slice(data);
            return;
        }
        self.add(time, data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writing_in_the_past_drops_the_future() {
        let mut channel = Channel::default();
        channel.add(0, &[0.0]);
        channel.add(10, &[1.0]);
        channel.add(20, &[2.0]);
        channel.add(30, &[3.0]);
        assert_eq!(channel.previous(30), Some((20, &[2.0][..])));
        assert_eq!(channel.previous(10), Some((0, &[0.0][..])));
        channel.add_if_different(20, &[2.0], 1e-6);
        assert_eq!(channel.previous(40), Some((30, &[3.0][..])));
        channel.add_if_different(20, &[5.0], 1e-6);
        assert_eq!(channel.previous(40), Some((20, &[5.0][..])));
    }
}
