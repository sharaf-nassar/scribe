//! How a Device ID is shown to people, on every side that shows one.

/// How many words stand for a Device ID when it is read aloud.
const WORD_COUNT: usize = 6;

/// A Device ID as lowercase hex, no separators.
#[must_use]
pub fn hex(device_id: &[u8; 32]) -> String {
    const DIGITS: &[u8] = b"0123456789abcdef";
    device_id
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 15])
        .filter_map(|nibble| DIGITS.get(usize::from(nibble)).copied().map(char::from))
        .collect()
}

/// The words that stand for a Device ID when two people compare it: one for
/// each of its leading bytes, separated by spaces. A computer shows these for
/// itself and a phone shows them for the computer it is about to trust.
#[must_use]
pub fn words(device_id: &[u8; 32]) -> String {
    device_id
        .iter()
        .take(WORD_COUNT)
        .filter_map(|&byte| WORDS.get(usize::from(byte)).copied())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Read-aloud fingerprint word list (research D8): exactly 256 deduplicated,
/// phonetically-distinct words, one per possible Device-ID byte value.
#[rustfmt::skip]
const WORDS: [&str; 256] = [
    "acid", "agent", "alien", "angle", "april", "aspen", "atom", "axis",
    "badge", "bamboo", "barley", "beach", "beam", "beaver", "bird", "blade",
    "board", "bonus", "boss", "brain", "bread", "brief", "brush", "buffalo",
    "bunny", "cactus", "canary", "canvas", "carpet", "cello", "charm", "chili",
    "cider", "city", "clever", "clock", "coach", "coffee", "copper", "cotton",
    "cover", "crane", "credit", "crimson", "cube", "dandy", "denim", "diamond",
    "dingo", "diver", "domino", "dragon", "dress", "duck", "earth", "echo",
    "egg", "elf", "emerald", "envoy", "ether", "exit", "fancy", "fence",
    "fiction", "finch", "flame", "flint", "flute", "foggy", "fork", "frost",
    "fungus", "galaxy", "gate", "gem", "giant", "glass", "globe", "goat",
    "gorilla", "grape", "gravel", "grill", "guitar", "guru", "hammer", "harp",
    "heart", "helm", "hex", "hippo", "hood", "hornet", "hound", "humble",
    "hydra", "igloo", "ingot", "iron", "ivy", "jazz", "jet", "jordan",
    "jumbo", "kayak", "keyhole", "kilt", "kite", "koala", "lake", "lance",
    "lark", "laurel", "ledge", "lentil", "lilac", "linen", "llama", "locust",
    "logic", "lucky", "lynx", "magnet", "manor", "market", "mason", "melody",
    "mercury", "meteor", "mimic", "mist", "moose", "mound", "muse", "nacho",
    "nectar", "nest", "nickel", "nomad", "nova", "nylon", "oats", "office",
    "onion", "orbit", "orion", "owl", "ozone", "palm", "pansy", "parade",
    "parsley", "patch", "peacock", "pebble", "penny", "petunia", "phoenix", "picnic",
    "pine", "pixel", "plasma", "plum", "poet", "poppy", "pottery", "prince",
    "proton", "puffin", "pumpkin", "puzzle", "quail", "quilt", "radar", "ragged",
    "ranch", "raven", "redwood", "relic", "rhino", "ridge", "river", "robot",
    "rope", "royal", "ruler", "rusty", "saffron", "salmon", "sand", "scene",
    "scone", "sculpt", "sedan", "shadow", "shear", "shine", "shrimp", "signal",
    "sketch", "sky", "smoke", "snow", "solid", "sorrel", "spark", "sphere",
    "spiral", "sprite", "squid", "statue", "stellar", "stork", "strand", "studio",
    "summit", "sweater", "syrup", "tapir", "teapot", "tent", "thunder", "timber",
    "tomato", "tornado", "track", "tribe", "tulip", "tunnel", "turtle", "tweed",
    "umbra", "upland", "urchin", "vanilla", "velvet", "vertex", "video", "violet",
    "vivid", "wagon", "wander", "wattle", "weasel", "wedge", "whisk", "window",
    "wolf", "wood", "wren", "yarn", "yield", "yogurt", "zephyr", "zinc",
];

#[cfg(test)]
mod tests {
    use super::{WORDS, hex, words};

    #[test]
    fn a_device_id_reads_as_hex_and_as_six_words() {
        let mut id = [0u8; 32];
        id[0] = 0xab;
        id[1] = 1;
        id[5] = 255;
        id[6] = 9;
        assert!(hex(&id).starts_with("ab01000000ff09"));
        assert_eq!(hex(&id).len(), 64);
        let spoken = words(&id);
        let parts: Vec<_> = spoken.split(' ').collect();
        assert_eq!(parts.len(), 6, "only the leading bytes are spoken");
        assert_eq!((parts[0], parts[1], parts[5]), (WORDS[0xab], WORDS[1], WORDS[255]));
    }

    #[test]
    fn every_byte_has_its_own_word() {
        let distinct: std::collections::HashSet<_> = WORDS.iter().collect();
        assert_eq!(distinct.len(), 256);
    }
}
