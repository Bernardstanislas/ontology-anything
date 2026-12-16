//! MBOX mailbox archives (`.mbox`, Gmail Takeout / Thunderbird / Apple Mail): splits
//! RFC 4155 `From ` message boundaries; [`crate::mail`] builds the communication graph
//! of `Person`, `Email` and attachment `Document` nodes with `SENT`, `SENT_TO`, `CC`,
//! `REPLIES_TO` (via `In-Reply-To` / `Message-ID`) and `HAS_ATTACHMENT` relations, each
//! citing the header line it comes from.

use tracing::{debug, info};

use crate::mail::{envelope, Envelope};
use crate::structured::Extracted;

/// True when the text opens with an mbox `From <sender> <date>` envelope line followed
/// by RFC 822 headers.
pub(crate) fn sniff_mbox(head: &str) -> bool {
    let mut lines = head.lines();
    let Some(first) = lines.next() else {
        return false;
    };
    if !is_from_separator(first) {
        return false;
    }
    let mut header_hits = 0usize;
    for l in lines.take(25) {
        let t = l.trim();
        if t.is_empty() {
            break;
        }
        let low = t.to_ascii_lowercase();
        if low.starts_with("from:")
            || low.starts_with("to:")
            || low.starts_with("subject:")
            || low.starts_with("date:")
            || low.starts_with("message-id:")
            || low.starts_with("received:")
        {
            header_hits += 1;
        }
    }
    header_hits >= 2
}

fn is_from_separator(line: &str) -> bool {
    let l = line.trim_end_matches('\r');
    let Some(rest) = l.strip_prefix("From ") else {
        return false;
    };
    // Must have at least `<sender> <timestamp...>` (e.g. `From alice@x.io Mon Dec 14 09:00:00 2026`).
    let mut parts = rest.split_whitespace();
    let Some(sender) = parts.next() else {
        return false;
    };
    let rest_count = parts.count();
    !sender.is_empty() && !sender.ends_with(':') && rest_count >= 3
}

/// Each message of the archive, read with the lines it has in the file.
pub(crate) fn envelopes(text: &str) -> Vec<Envelope> {
    let mut raw_messages: Vec<(u32, String)> = Vec::new();
    let mut cur_line = 1u32;
    let mut cur_buf = String::new();
    let mut in_msg = false;

    for (idx, line) in text.lines().enumerate() {
        let ln = idx as u32 + 1;
        if is_from_separator(line) {
            if in_msg && !cur_buf.trim().is_empty() {
                raw_messages.push((cur_line, std::mem::take(&mut cur_buf)));
            }
            cur_buf.clear();
            in_msg = true;
            cur_line = ln + 1;
            continue;
        }
        if in_msg {
            // Unescape `>From ` mboxrd/mboxo quoting; one file line stays one line.
            if let Some(rest) = line.strip_prefix(">From ") {
                cur_buf.push_str("From ");
                cur_buf.push_str(rest);
            } else {
                cur_buf.push_str(line);
            }
            cur_buf.push('\n');
        }
    }
    if in_msg && !cur_buf.trim().is_empty() {
        raw_messages.push((cur_line, cur_buf));
    }
    raw_messages
        .iter()
        .filter_map(|(ln, raw)| match envelope(raw.as_bytes(), *ln) {
            Ok(e) => Some(e),
            Err(e) => {
                debug!(line = ln, error = %e, "mbox message skipped");
                None
            }
        })
        .collect()
}

/// The archive as a graph; attachments are `Document` nodes named by their files.
pub(crate) fn convert(text: &str) -> crate::Result<Extracted> {
    let m = crate::mail::mbox(text)?;
    info!(
        nodes = m.graph.nodes.len(),
        edges = m.graph.edges.len(),
        "mbox read"
    );
    Ok(Extracted {
        graph: m.graph,
        prose: Vec::new(),
        title: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mbox_threads_and_people() {
        let mbox = "From alice@acme.example Mon Dec 14 09:00:00 2026\n\
From: Alice Park <alice@acme.example>\n\
To: Priya Natarajan <priya@acme.example>\n\
Subject: Launch Plan\n\
Date: Mon, 14 Dec 2026 09:00:00 +0000\n\
Message-ID: <m1@acme.example>\n\
\n\
Ready for launch.\n\
\n\
From priya@acme.example Mon Dec 14 09:15:00 2026\n\
From: Priya Natarajan <priya@acme.example>\n\
To: Alice Park <alice@acme.example>\n\
Subject: Re: Launch Plan\n\
Date: Mon, 14 Dec 2026 09:15:00 +0000\n\
Message-ID: <m2@acme.example>\n\
In-Reply-To: <m1@acme.example>\n\
\n\
Confirmed!\n";
        assert!(sniff_mbox(mbox));
        let ex = convert(mbox).unwrap();
        assert_eq!(
            ex.graph.nodes.iter().filter(|n| n.kind == "Email").count(),
            2
        );
        assert_eq!(
            ex.graph.nodes.iter().filter(|n| n.kind == "Person").count(),
            2
        );
        assert!(ex.graph.edges.iter().any(|e| e.kind == "REPLIES_TO"));
        assert!(ex.graph.edges.iter().any(|e| e.kind == "SENT"));
        assert!(ex.graph.edges.iter().any(|e| e.kind == "SENT_TO"));
        // Each person cites the header line that names them, not the message start.
        let priya = ex.graph.get("person:priya@acme.example").unwrap();
        assert_eq!(priya.cites[0].at.line, Some(3));
        assert_eq!(
            priya.cites[0].quote,
            "To: Priya Natarajan <priya@acme.example>"
        );
        let sent_to: Vec<Option<u32>> = ex
            .graph
            .edges
            .iter()
            .filter(|e| e.kind == "SENT_TO")
            .map(|e| e.cites[0].at.line)
            .collect();
        assert_eq!(sent_to, [Some(3), Some(12)]);
    }

    #[test]
    fn mbox_reads_attachment_bytes_and_cc_lines() {
        let mbox = "From alice@acme.example Mon Dec 14 09:00:00 2026\n\
From: Alice Park <alice@acme.example>\n\
To: Bob Lee <bob@acme.example>\n\
Cc: Carol Diaz <carol@acme.example>,\n\x20Dan Kim <dan@acme.example>\n\
Subject: Orders\n\
Content-Type: multipart/mixed; boundary=\"b\"\n\
\n\
--b\n\
Content-Type: text/plain\n\
\n\
Attached.\n\
--b\n\
Content-Type: text/csv; name=\"orders.csv\"\n\
Content-Disposition: attachment; filename=\"orders.csv\"\n\
Content-Transfer-Encoding: base64\n\
\n\
aWQsaXRlbQoxLEJvbHQK\n\
--b--\n";
        let m = crate::mail::mbox(mbox).unwrap();
        assert_eq!(m.attachments.len(), 1);
        assert_eq!(
            m.attachments[0].data.as_deref(),
            Some(&b"id,item\n1,Bolt\n"[..])
        );
        let dan = m.graph.get("person:dan@acme.example").unwrap();
        // Folded Cc header: cited at the line it starts on.
        assert_eq!(dan.cites[0].at.line, Some(4));
        let doc = m.graph.get(&m.attachments[0].node).unwrap();
        assert_eq!(doc.kind, "Document");
        assert_eq!(doc.cites[0].at.line, Some(14));
    }
}
