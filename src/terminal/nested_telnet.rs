#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Boundary {
    Connected,
    PeerReached,
    Closed,
    StartupFailed,
}

#[derive(Default)]
enum State {
    #[default]
    Shell,
    Starting(Option<String>),
    Connected,
}

#[derive(Default)]
pub(super) struct NestedTelnet {
    state: State,
    line: Vec<u8>,
    overflow: bool,
}

impl NestedTelnet {
    pub(super) fn allows_directory_follow(&self) -> bool {
        matches!(self.state, State::Shell)
    }

    pub(super) fn launched(&mut self, program: &str, previous_prompt: Option<&str>) {
        let name = program
            .trim_matches(['\'', '"'])
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default();
        if self.allows_directory_follow()
            && ["telnet", "telnet.exe", "inetutils-telnet", "netkit-telnet"]
                .iter()
                .any(|client| name.eq_ignore_ascii_case(client))
        {
            self.state = State::Starting(previous_prompt.map(str::to_owned));
        }
    }

    pub(super) fn prompt(&mut self, prompt: &str) {
        if let State::Starting(previous_prompt) = &self.state {
            match prompt.trim() {
                "telnet>" | "Microsoft Telnet>" => self.state = State::Connected,
                _ if previous_prompt.as_deref() == Some(prompt) => self.state = State::Shell,
                _ => {}
            }
        }
    }

    pub(super) fn apply(&mut self, boundary: Boundary) {
        match boundary {
            Boundary::Connected => self.state = State::Connected,
            Boundary::PeerReached if matches!(self.state, State::Starting(_)) => {
                self.state = State::Connected;
            }
            Boundary::Closed => self.state = State::Shell,
            Boundary::StartupFailed if matches!(self.state, State::Starting(_)) => {
                self.state = State::Shell;
            }
            _ => {}
        }
    }

    // Client diagnostics share the PTY with the underlying shell. Keep their offsets so
    // a close and the next outer-shell OSC 7 in the same read are processed in order.
    pub(super) fn scan(&mut self, bytes: &[u8]) -> Vec<(usize, Boundary)> {
        let mut markers = Vec::new();
        for (offset, &byte) in bytes.iter().enumerate() {
            if byte != b'\n' {
                if self.line.len() < 256 {
                    self.line.push(byte);
                } else {
                    self.overflow = true;
                }
                continue;
            }
            if !self.overflow
                && let Ok(line) = std::str::from_utf8(&self.line)
                && let Some(boundary) = boundary(line.trim())
            {
                markers.push((offset + 1, boundary));
            }
            self.line.clear();
            self.overflow = false;
        }
        markers
    }
}

fn boundary(line: &str) -> Option<Boundary> {
    if line == "Escape character is '^]'." {
        Some(Boundary::Connected)
    } else if line.starts_with("Connected to ") {
        Some(Boundary::PeerReached)
    } else if matches!(
        line.trim_end_matches('.'),
        "Connection closed by foreign host"
            | "Connection closed"
            | "Connection to host lost"
            | "Foreign host closed connection"
    ) {
        Some(Boundary::Closed)
    } else if line.starts_with("telnet: Unable to connect to remote host")
        || line.contains("Could not open connection to the host")
        || (line.contains("telnet") && line.ends_with("command not found"))
    {
        Some(Boundary::StartupFailed)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holds_the_outer_directory_until_a_nested_client_closes() {
        let mut client = NestedTelnet::default();
        assert!(client.allows_directory_follow());
        client.launched("/usr/bin/telnet", Some("root@host:~# "));
        assert!(!client.allows_directory_follow());
        for (_, event) in client.scan(b"Connected to host.\r\nEscape character is '^") {
            client.apply(event);
        }
        for (_, event) in client.scan(b"]'.\r\n") {
            client.apply(event);
        }
        client.prompt("root@host:~# ");
        client.prompt("root@host:/tmp# ");
        assert!(!client.allows_directory_follow());
        let markers =
            client.scan(b"Connection closed by foreign host.\r\n\x1b]7;file://host/tmp\x07");
        assert_eq!(markers, [(36, Boundary::Closed)]);
        client.apply(markers[0].1);
        assert!(client.allows_directory_follow());
    }

    #[test]
    fn reopens_directory_following_after_a_failed_start() {
        let mut client = NestedTelnet::default();
        client.launched("telnet.exe", Some(r"C:\>"));
        assert!(!client.allows_directory_follow());
        client.prompt(r"C:\>");
        assert!(client.allows_directory_follow());

        client.launched("telnet", None);
        for (_, event) in
            client.scan(b"telnet: Unable to connect to remote host: Connection refused\n")
        {
            client.apply(event);
        }
        assert!(client.allows_directory_follow());

        for (_, event) in client.scan(b"Connected to something else.\n") {
            client.apply(event);
        }
        assert!(client.allows_directory_follow());
    }
}
