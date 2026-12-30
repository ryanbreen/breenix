//! The characters beside the letters: dashes, quotation marks, arrows, signs, and shapes, which
//! programs such as dialog, htop, tmux, and systemctl draw their screens with.

/// The characters of the table that `marks` gives, in its order.
pub const MARKS: [char; 79] = [
    'π', '‐', '–', '—', '‘', '’', '‚', '“', '”', '„', '†', '‡', '•', '…', '′', '″', '‹', '›', '€', '←', '↑', '→',
    '↓', '↔', '↕', '↖', '↗', '↘', '↙', '↵', '↻', '⇐', '⇑', '⇒', '⇓', '−', '∙', '√', '∞', '≈', '≠', '≡', '≤', '≥',
    '⎺', '⎻', '⎼', '⎽', '■', '□', '▪', '▫', '▬', '▲', '△', '▴', '▶', '▷', '▸', '▼', '▽', '▾', '◀', '◁', '◂', '◆',
    '◇', '○', '●', '◦', '★', '✓', '✔', '✕', '✖', '✗', '✘', '❮', '❯',
];
