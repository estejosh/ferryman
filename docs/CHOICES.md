# Choices: buttons instead of typing

A person working with the fleet should never type what a button can say. There are two ways to ask, and both give buttons with writing optional.

| You need | Use | Where the person answers |
| --- | --- | --- |
| One decision: this or that | `ferry_ask_human` with `options` (2 to 6 buttons), or without it for approve / reject | Dashboard, phone app and Telegram |
| Many things judged, or anything heard or seen | `ferry choices add` | Dashboard, **Choices** page, on a computer or a phone browser |

An answer to `options` comes back with state `chosen` and the button's words in `note`. It is never an approval.

## Handing over a set

```
ferry choices add --project natv --id narrator-voices --title "Narrator voices" \
    --question "Would you use this voice on the show?" \
    --button Keep --button Maybe --button No \
    --reason "Too young" --reason Robotic --reason "Too flat" \
    ./auditions
```

Each sound, picture or video in the folder becomes one item, named from its file. The person hears one, presses a button, and the next one plays. On a keyboard, 1 to 9 answer. Reasons are optional taps and a note is one tap away. Every press is saved at once, so they can stop and carry on later, on another device.

- **Pick one out of a few:** add `--pick-one`. All are shown side by side, with "None of these".
- **Your own titles, details, buttons per item, or several files per item:** write a `set.json` and use `ferry choices add --id ID --set set.json`. Files are looked for beside it.

```json
{ "title": "Narrator voices", "question": "Would you use this voice?",
  "buttons": ["Keep", "Maybe", "No"], "reasons": ["Robotic"], "pick_one": false,
  "items": [{ "id": "v1", "title": "Voice 1", "detail": "Low, older woman", "files": ["v1.mp3"] }] }
```

- **Comparing:** give an item several `files` and a `captions` list in the same order, such as `["This voice", "Sounds close to: Elara"]`. The first one plays by itself.
- **Adding more later:** run it again with the same `--id`. Answers already given are kept.
- **Limits:** 2,000 items, 12 buttons, 64 MB a file. Sound: mp3, m4a, ogg, opus, wav, flac. Pictures: png, jpg, webp, gif, svg. Video: mp4, webm. Prefer mp3 or ogg to wav for a phone.

## Reading the answers

`ferry choices answers narrator-voices --project natv` prints JSON: `done`, `left`, and for each item its `answer`, `reasons` and `note`. `done` is true when every item is answered or the person pressed "I'm finished". Use the answers there; never ask the person to repeat them in chat.

## Where it lives

`<channel>/files/choices/<id>/` holds `set.json`, the files and `answers.json`. It syncs with the channel like an order's files, so any machine can hand over a set and read the answers, and it is left out of the channel's git history. Answers are taste, not authority: they are unsigned, and nothing may read one as an approval.
