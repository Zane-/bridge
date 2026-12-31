//! Whether something said in a call addresses an agent or only mentions it.
//!
//! "Neon, what broke?" and "what do you think, Neon?" address Neon. "I asked Neon to fix that"
//! does not, and gives it no turn.

/// How a line addresses an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Address {
    /// Calls on it and adds nothing: "Neon, go ahead".
    CallOn,
    /// Puts something new to it: "Neon, what broke?".
    Question,
    /// Tells it to stay quiet: "never mind, Neon".
    Stop,
}

/// Words that may come before a name without making it part of the sentence.
const FILLERS: &[&str] = &[
    "hey", "hi", "hello", "ok", "okay", "so", "and", "but", "yes", "yeah", "yep", "alright",
    "right", "now", "well", "um", "uh", "er", "hmm", "oh", "actually", "also", "then", "no",
    "cool", "great", "good", "thanks", "sorry",
];

/// Phrases that call on whoever is named right after them.
const CALLS: &[&str] = &[
    "call on",
    "calling on",
    "let s hear from",
    "lets hear from",
    "let us hear from",
    "let s hear",
    "over to",
    "go ahead",
    "your turn",
];

/// Phrases that, right after a leading name with no comma, show it is being spoken to.
const OPENERS: &[&str] = &[
    "can you",
    "could you",
    "would you",
    "will you",
    "can we",
    "can i",
    "do you",
    "did you",
    "are you",
    "have you",
    "were you",
    "you",
    "your",
    "any",
    "go ahead",
    "please",
    "tell",
    "give",
    "walk",
    "check",
    "look",
    "show",
    "explain",
    "summarize",
    "take",
    "what",
    "how",
    "why",
    "where",
    "when",
    "which",
    "thoughts",
    "over to you",
];

/// Openers that count only in a question, as they also start statements about someone.
const QUESTION_OPENERS: &[&str] = &["is", "does", "has", "was", "can", "should", "who", "status"];

/// Words a call-on may be made of. Anything else puts something new to the agent.
const CALL_ON_WORDS: &[&str] = &[
    "go",
    "ahead",
    "what",
    "do",
    "you",
    "think",
    "your",
    "turn",
    "yes",
    "yeah",
    "okay",
    "ok",
    "sure",
    "please",
    "so",
    "and",
    "now",
    "thoughts",
    "any",
    "had",
    "have",
    "something",
    "to",
    "say",
    "add",
    "let",
    "lets",
    "s",
    "us",
    "hear",
    "it",
    "from",
    "well",
    "alright",
    "right",
    "hey",
    "hi",
    "um",
    "uh",
    "tell",
    "me",
    "on",
    "call",
    "calling",
    "over",
    "up",
    "the",
    "floor",
    "is",
    "yours",
    "got",
    "with",
    "hand",
    "raised",
    "about",
    "that",
    "this",
];

/// Words that make up thanks or praise, which asks for nothing.
const THANKS_WORDS: &[&str] = &[
    "thanks", "thank", "you", "nice", "good", "great", "work", "job", "one", "bye", "goodbye",
    "see", "later", "cheers", "perfect", "awesome", "very", "much", "really",
];

/// Words that mark thanks or praise as such.
const THANKS_MARKERS: &[&str] = &[
    "thanks", "thank", "nice", "good", "great", "bye", "goodbye", "cheers", "perfect", "awesome",
];

/// Words a request to stay quiet may be made of.
const STOP_WORDS: &[&str] = &[
    "stop",
    "never",
    "mind",
    "nevermind",
    "cancel",
    "not",
    "now",
    "hold",
    "on",
    "thanks",
    "wait",
    "please",
    "ok",
    "okay",
    "talking",
    "it",
];

/// A trailing name after one of these is the object of the sentence.
const TAKES_AN_OBJECT: &[&str] = &[
    "to", "ask", "asked", "tell", "told", "with", "by", "from", "about", "of", "for", "like",
    "and", "or", "than", "the", "a", "see", "saw", "meet", "ping", "use", "used",
];

/// One word, and whether punctuation that sets a name apart follows it.
struct Token {
    word: String,
    comma: bool,
}

struct Sentence {
    tokens: Vec<Token>,
    question: bool,
}

fn sentences(text: &str) -> Vec<Sentence> {
    let mut done = Vec::new();
    let mut tokens: Vec<Token> = Vec::new();
    let mut word = String::new();
    for c in text.chars().chain(std::iter::once('\n')) {
        if c.is_alphanumeric() {
            word.extend(c.to_lowercase());
            continue;
        }
        if !word.is_empty() {
            tokens.push(Token {
                word: std::mem::take(&mut word),
                comma: false,
            });
        }
        match c {
            ',' | ':' | '—' | '–' => {
                if let Some(last) = tokens.last_mut() {
                    last.comma = true;
                }
            }
            '.' | '?' | '!' | ';' | '\n' if !tokens.is_empty() => done.push(Sentence {
                tokens: std::mem::take(&mut tokens),
                question: c == '?',
            }),
            _ => {}
        }
    }
    done
}

/// The words of a name, as they are matched.
fn words(name: &str) -> Vec<String> {
    name.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// What a person might call an agent: its handle, the first part of it, and its display name.
#[must_use]
pub fn spoken_names(agent_id: &str, display_name: Option<&str>) -> Vec<String> {
    let first = agent_id
        .split_once('-')
        .map(|(first, _)| first)
        .filter(|first| first.chars().count() >= 3);
    let mut names: Vec<String> = Vec::new();
    for name in [Some(agent_id), first, display_name].into_iter().flatten() {
        let name = words(name).join(" ");
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// How many tokens from `at` spell one of `names`, taking the longest.
fn name_at(tokens: &[Token], at: usize, names: &[Vec<String>]) -> usize {
    names
        .iter()
        .filter(|name| {
            tokens
                .get(at..at + name.len())
                .is_some_and(|said| said.iter().map(|t| &t.word).eq(name.iter()))
        })
        .map(Vec::len)
        .max()
        .unwrap_or(0)
}

fn joined(tokens: &[Token]) -> String {
    tokens
        .iter()
        .map(|t| t.word.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

fn starts_with_phrase(text: &str, phrases: &[&str]) -> bool {
    phrases.iter().any(|phrase| {
        text.strip_prefix(phrase)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
    })
}

fn all_in(tokens: &[&Token], words: &[&str]) -> bool {
    tokens.iter().all(|t| words.contains(&t.word.as_str()))
}

fn has_any(tokens: &[&Token], words: &[&str]) -> bool {
    tokens.iter().any(|t| words.contains(&t.word.as_str()))
}

/// What the words around an addressed name ask for, or `None` when they are only thanks.
fn classify(rest: &[&Token]) -> Option<Address> {
    if rest.is_empty() {
        return Some(Address::CallOn);
    }
    let said = rest
        .iter()
        .map(|t| t.word.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    if all_in(rest, STOP_WORDS)
        && (has_any(rest, &["stop", "nevermind", "cancel"])
            || said.contains("never mind")
            || said.contains("not now"))
    {
        return Some(Address::Stop);
    }
    if all_in(rest, THANKS_WORDS) && has_any(rest, THANKS_MARKERS) {
        return None;
    }
    if all_in(rest, CALL_ON_WORDS) {
        Some(Address::CallOn)
    } else {
        Some(Address::Question)
    }
}

/// How one sentence addresses the agent named `names`, if it does.
fn in_sentence(
    sentence: &Sentence,
    names: &[Vec<String>],
    others: &[Vec<String>],
) -> Option<Address> {
    let tokens = &sentence.tokens;
    let mut found: Option<Address> = None;
    let mut at = 0;
    while at < tokens.len() {
        let length = name_at(tokens, at, names);
        if length == 0 {
            at += 1;
            continue;
        }
        let end = at + length;
        let before = &tokens[..at];
        // Only fillers and other agents may come before a name that leads the sentence.
        let mut lead = 0;
        while lead < before.len() {
            let other = name_at(before, lead, others);
            if other > 0 {
                lead += other;
            } else if FILLERS.contains(&before[lead].word.as_str()) {
                lead += 1;
            } else {
                break;
            }
        }
        // "Neon and Opus, ..." and "Neon, Opus, ..." address both.
        let mut after_names = end;
        loop {
            let and = usize::from(tokens.get(after_names).is_some_and(|t| t.word == "and"));
            let other = name_at(tokens, after_names + and, others);
            if other == 0 {
                break;
            }
            after_names += and + other;
        }
        let after = &tokens[after_names..];
        let after_text = joined(after);
        let comma_after = tokens[after_names - 1].comma;
        let comma_before = before.last().is_some_and(|t| t.comma);
        let opens = starts_with_phrase(&after_text, OPENERS)
            || (sentence.question && starts_with_phrase(&after_text, QUESTION_OPENERS));
        let before_text = joined(before);
        let without_fillers = before
            .iter()
            .skip_while(|t| FILLERS.contains(&t.word.as_str()))
            .map(|t| t.word.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let called =
            CALLS.contains(&without_fillers.as_str()) || CALLS.contains(&before_text.as_str());
        let trailing = after.iter().all(|t| t.word == "please");
        let how = if called {
            classify(&after.iter().collect::<Vec<_>>())
        } else if lead == before.len() {
            if after.is_empty() || comma_after || opens {
                // Fillers in front say nothing about what is asked, but "thanks" does.
                let thanked = before.iter().any(|t| t.word == "thanks") && after.is_empty();
                if thanked {
                    None
                } else {
                    classify(&after.iter().collect::<Vec<_>>())
                }
            } else {
                None
            }
        } else if trailing {
            let asks_you = before.iter().any(|t| t.word == "you" || t.word == "your")
                || before
                    .last()
                    .is_some_and(|t| t.word == "ahead" || t.word == "please");
            let object = before
                .last()
                .is_some_and(|t| TAKES_AN_OBJECT.contains(&t.word.as_str()));
            if comma_before || (asks_you && !object) {
                classify(&before.iter().collect::<Vec<_>>())
            } else {
                None
            }
        } else if comma_before && comma_after && opens {
            classify(&before.iter().chain(after).collect::<Vec<_>>())
        } else {
            None
        };
        found = found.max(how);
        at = end;
    }
    found
}

/// How `text` addresses the agent answering to `names`. `others` are the names of the other agents
/// in the call, so that a list of names addresses each of them.
#[must_use]
pub fn address(text: &str, names: &[String], others: &[String]) -> Option<Address> {
    let names: Vec<Vec<String>> = names.iter().map(|n| words(n)).collect();
    let others: Vec<Vec<String>> = others
        .iter()
        .map(|n| words(n))
        .filter(|n| !names.contains(n))
        .collect();
    let sentences = sentences(text);
    let mut found: Option<Address> = None;
    for (index, sentence) in sentences.iter().enumerate() {
        let Some(mut how) = in_sentence(sentence, &names, &others) else {
            continue;
        };
        // "Neon. What broke?" puts the question to Neon.
        let only_a_name = how == Address::CallOn
            && sentence.tokens.len() <= 2
            && sentences[index + 1..].iter().any(|later| later.question);
        if only_a_name {
            how = Address::Question;
        }
        found = found.max(Some(how));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn neon(text: &str) -> Option<Address> {
        let others = [
            spoken_names("opus-mac", Some("Tuppence")),
            spoken_names("claude-dev", None),
        ]
        .concat();
        address(text, &spoken_names("neon-mac", None), &others)
    }

    #[test]
    fn an_agent_is_named_by_handle_first_part_or_display_name() {
        assert_eq!(
            spoken_names("opus-mac", Some("Tuppence")),
            ["opus mac", "opus", "tuppence"]
        );
        assert_eq!(spoken_names("qa-bot", None), ["qa bot"]);
        let names = spoken_names("opus-mac", Some("Tuppence"));
        for said in [
            "Opus, what broke?",
            "can you check that, tuppence?",
            "OPUS MAC, status",
            "opus-mac: status",
        ] {
            assert!(address(said, &names, &[]).is_some(), "{said}");
        }
        for said in ["that was opuses", "tuppenceworth, go", "what broke?"] {
            assert_eq!(address(said, &names, &[]), None, "{said}");
        }
    }

    #[test]
    fn a_passing_mention_gives_no_turn() {
        for said in [
            "I asked Neon to fix that yesterday.",
            "Neon said it was fine.",
            "We should give it to Neon",
            "we should ask Neon",
            "Yesterday, Neon broke the build.",
            "That was Neon's PR",
            "Neon and Opus disagreed about it.",
            "Did you talk to Neon",
            "The review from Neon looks right.",
            "Neon broke the build again",
            "I think Neon is the problem",
            "Nice work, Neon.",
            "Thanks Neon",
            "Thank you, Neon!",
            "you should ask neon",
        ] {
            assert_eq!(neon(said), None, "{said}");
        }
    }

    #[test]
    fn a_bare_call_on_adds_nothing() {
        for said in [
            "Neon?",
            "Neon, go ahead.",
            "Go ahead Neon",
            "what do you think, Neon?",
            "What do you think about that, Neon?",
            "Okay, Neon, your turn",
            "call on Neon",
            "Let's hear from Neon.",
            "over to you Neon",
            "Hey Neon",
            "Yes, Neon?",
            "Neon mac, thoughts?",
            "Opus and Neon, thoughts?",
            "Neon, Opus, what do you think?",
        ] {
            assert_eq!(neon(said), Some(Address::CallOn), "{said}");
        }
    }

    #[test]
    fn a_question_is_put_to_whoever_is_addressed() {
        for said in [
            "Neon, what broke?",
            "Neon what broke",
            "Neon can you check the tests",
            "what about the migration, Neon?",
            "So, Neon, is the build green?",
            "Neon is the build green?",
            "Neon. What broke last night?",
            "Right. Neon, walk us through it.",
            "Can you take that one, Neon",
            "Neon and Opus, which of you has the fix?",
        ] {
            assert_eq!(neon(said), Some(Address::Question), "{said}");
        }
    }

    #[test]
    fn an_agent_can_be_told_to_stay_quiet() {
        for said in ["Neon, stop.", "never mind, Neon", "Not now, Neon."] {
            assert_eq!(neon(said), Some(Address::Stop), "{said}");
        }
        assert_eq!(
            neon("Neon, stop the server and tell me why"),
            Some(Address::Question)
        );
    }
}
