//! Simple retrieval for "Ask about the document": the extracted text is cut into overlapping
//! chunks (with their page numbers), and chunks are ranked against the question with TF-IDF
//! weighting in the BM25 form (term frequency saturation + length normalization). Arabic-aware
//! folding (see [`crate::text::fold`]), light stop-word lists for English, Arabic and Turkish.

use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
pub struct Chunk {
    /// 0-based first and last page.
    pub page_from: u32,
    pub page_to: u32,
    pub text: String,
}

/// Target chunk size in characters.
pub const CHUNK_CHARS: usize = 1400;

/// Cut page texts into chunks of about [`CHUNK_CHARS`] characters, on paragraph / sentence /
/// word boundaries, with a small overlap so an answer split across a boundary is still found.
pub fn chunk_pages(pages: &[(u32, &str)]) -> Vec<Chunk> {
    let mut out = Vec::new();
    for &(page, text) in pages {
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let chars: Vec<(usize, char)> = text.char_indices().collect();
        let mut start = 0usize; // char index
        while start < chars.len() {
            let mut end = (start + CHUNK_CHARS).min(chars.len());
            if end < chars.len() {
                // Prefer a paragraph break, then a sentence end, then a space, in the last third.
                let lo = start + CHUNK_CHARS * 2 / 3;
                let pick = |pred: &dyn Fn(char) -> bool| (lo..end).rev().find(|&i| pred(chars[i].1));
                if let Some(i) = pick(&|c| c == '\n').or_else(|| pick(&|c| matches!(c, '.' | '!' | '?' | '؟' | '。'))).or_else(|| pick(&|c| c == ' ')) {
                    end = i + 1;
                }
            }
            let a = chars[start].0;
            let b = if end < chars.len() { chars[end].0 } else { text.len() };
            let piece = text[a..b].trim();
            if !piece.is_empty() {
                out.push(Chunk { page_from: page, page_to: page, text: piece.to_owned() });
            }
            if end >= chars.len() {
                break;
            }
            // ~10 % overlap.
            start = end.saturating_sub(CHUNK_CHARS / 10).max(start + 1);
        }
    }
    // Merge tiny chunks into the previous one (short pages, headings).
    let mut merged: Vec<Chunk> = Vec::with_capacity(out.len());
    for c in out {
        match merged.last_mut() {
            Some(p) if p.text.chars().count() + c.text.chars().count() < CHUNK_CHARS / 2 => {
                p.text.push('\n');
                p.text.push_str(&c.text);
                p.page_to = c.page_to;
            }
            _ => merged.push(c),
        }
    }
    merged
}

const STOP: &[&str] = &[
    // English
    "the", "a", "an", "and", "or", "of", "to", "in", "on", "for", "is", "are", "was", "were", "be", "it", "this", "that", "with", "as",
    "by", "at", "from", "what", "which", "who", "how", "why", "when", "does", "do", "did", "about", "can", "you", "me", "i", "explain",
    "tell", "please", "there", "their", "its", "into", "than", "then", "so", "if", "not", "no", "but",
    // Arabic (folded forms)
    "في", "من", "علي", "الي", "عن", "ان", "او", "ما", "ماذا", "هل", "هو", "هي", "هذا", "هذه", "ذلك", "التي", "الذي", "كيف", "لماذا", "مع",
    "كان", "قد", "لا", "و", "ثم", "كل", "بين", "عند",
    // Turkish
    "ve", "bir", "bu", "da", "de", "ile", "için", "icin", "ne", "nedir", "mi", "mı", "mu", "mü", "olarak", "gibi", "daha", "çok", "en",
];

/// Folded tokens without stop words.
pub fn tokens(s: &str) -> Vec<String> {
    let f = crate::text::fold(s);
    f.split(|c: char| !(c.is_alphanumeric()))
        .filter(|t| t.chars().count() >= 2 && !STOP.contains(t))
        .map(|t| {
            // Arabic: strip the definite article for matching ("الكتاب" ~ "كتاب").
            let t = t.strip_prefix("ال").filter(|r| r.chars().count() >= 2).unwrap_or(t);
            t.to_owned()
        })
        .collect()
}

/// Pre-tokenized chunks for ranking.
pub struct Index {
    pub chunks: Vec<Chunk>,
    tf: Vec<HashMap<String, u32>>,
    len: Vec<f32>,
    df: HashMap<String, u32>,
    avg_len: f32,
}

impl Index {
    pub fn new(chunks: Vec<Chunk>) -> Index {
        let mut tf = Vec::with_capacity(chunks.len());
        let mut len = Vec::with_capacity(chunks.len());
        let mut df: HashMap<String, u32> = HashMap::new();
        for c in &chunks {
            let mut m: HashMap<String, u32> = HashMap::new();
            let toks = tokens(&c.text);
            len.push(toks.len() as f32);
            for t in toks {
                *m.entry(t).or_default() += 1;
            }
            for k in m.keys() {
                *df.entry(k.clone()).or_default() += 1;
            }
            tf.push(m);
        }
        let avg_len = if len.is_empty() { 1.0 } else { (len.iter().sum::<f32>() / len.len() as f32).max(1.0) };
        Index { chunks, tf, len, df, avg_len }
    }

    /// Chunk indices ranked by relevance to `query` (best first), at most `k`, only those that
    /// match at least one query term. `pages`: optional inclusive page filter (chapter scope).
    pub fn rank(&self, query: &str, k: usize, pages: Option<(u32, u32)>) -> Vec<(usize, f32)> {
        const K1: f32 = 1.4;
        const B: f32 = 0.75;
        let mut q = tokens(query);
        q.sort();
        q.dedup();
        let n = self.chunks.len() as f32;
        let mut scored: Vec<(usize, f32)> = (0..self.chunks.len())
            .filter(|&i| pages.is_none_or(|(a, b)| self.chunks[i].page_to >= a && self.chunks[i].page_from <= b))
            .filter_map(|i| {
                let mut s = 0.0;
                for t in &q {
                    let f = *self.tf[i].get(t).unwrap_or(&0) as f32;
                    if f == 0.0 {
                        continue;
                    }
                    let df = *self.df.get(t).unwrap_or(&0) as f32;
                    let idf = ((n - df + 0.5) / (df + 0.5) + 1.0).ln();
                    s += idf * f * (K1 + 1.0) / (f + K1 * (1.0 - B + B * self.len[i] / self.avg_len));
                }
                (s > 0.0).then_some((i, s))
            })
            .collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        scored.truncate(k);
        scored
    }

    /// Best chunks for `query` within a character budget, in document order, as
    /// `(label, text)` pairs ("Page 3" / "Pages 3–4").
    pub fn context(&self, query: &str, budget_chars: usize, pages: Option<(u32, u32)>) -> Vec<(u32, u32, String)> {
        let mut picked: Vec<usize> = vec![];
        let mut used = 0;
        for (i, _) in self.rank(query, 24, pages) {
            let l = self.chunks[i].text.chars().count();
            if used + l > budget_chars && !picked.is_empty() {
                continue;
            }
            used += l;
            picked.push(i);
            if used >= budget_chars {
                break;
            }
        }
        picked.sort();
        picked.into_iter().map(|i| (self.chunks[i].page_from, self.chunks[i].page_to, self.chunks[i].text.clone())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_cover_text_and_keep_pages() {
        let long = "Sentence number one is here. ".repeat(120);
        let pages = [(0u32, long.as_str()), (1, "Short page."), (2, "")];
        let c = chunk_pages(&pages);
        assert!(c.len() >= 3);
        assert!(c.iter().all(|x| x.text.chars().count() <= CHUNK_CHARS));
        assert_eq!(c.last().unwrap().page_to, 1);
        assert!(c[0].text.ends_with('.'));
    }

    #[test]
    fn ranking_finds_the_right_chunk() {
        let chunks = vec![
            Chunk { page_from: 0, page_to: 0, text: "The mitochondria is the powerhouse of the cell. Cells need energy.".into() },
            Chunk { page_from: 4, page_to: 4, text: "Photosynthesis converts light energy into chemical energy in chloroplasts.".into() },
            Chunk { page_from: 9, page_to: 9, text: "The French revolution began in 1789 in Paris.".into() },
            Chunk { page_from: 12, page_to: 12, text: "يقع المسجد الأقصى في مدينة القدس.".into() },
        ];
        let idx = Index::new(chunks);
        let r = idx.rank("What do chloroplasts do with light?", 3, None);
        assert_eq!(r[0].0, 1);
        let r = idx.rank("When did the revolution start?", 3, None);
        assert_eq!(r[0].0, 2);
        // Arabic with folding and the article stripped: "قدس" matches "القدس", "اقصي" matches "الأقصى".
        let r = idx.rank("أين يقع الاقصى؟", 3, None);
        assert_eq!(r[0].0, 3);
        // Stop words only → nothing.
        assert!(idx.rank("what is the", 3, None).is_empty());
        // Page scope.
        assert!(idx.rank("energy", 3, Some((9, 20))).is_empty());
        assert_eq!(idx.rank("energy", 3, Some((0, 5))).len(), 2);
        // Context respects the budget and returns document order.
        let ctx = idx.context("energy cell light", 10_000, None);
        assert_eq!(ctx.iter().map(|c| c.0).collect::<Vec<_>>(), vec![0, 4]);
    }

    #[test]
    fn tokens_fold_and_drop_stop_words() {
        assert_eq!(tokens("The Cells, and THE cell!"), vec!["cells", "cell"]);
        assert_eq!(tokens("في المكتبة"), vec!["مكتبه"]);
    }
}
