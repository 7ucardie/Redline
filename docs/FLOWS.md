# Redline: flows

How the common questions go, step by step, with the names of the menus and dialogs as they are in the app. The diagrams are [Mermaid](https://mermaid.js.org), which GitHub draws.

## My Mac is slow, or the fan is on

```mermaid
flowchart TD
    A["Open Redline"] --> B["Sort by CPU %<br/>(or Memory)"]
    B --> C["Select the top process"]
    C --> D["Inspector › Overview:<br/>what it is, who started it,<br/>who signed it"]
    D --> E{"Expected?"}
    E -- "yes" --> F["Leave it"]
    E -- "not sure" --> G["Sample:<br/>where it spends its time"]
    E -- "no" --> H["Process › Quit Process…<br/>or Force Quit Process…"]
    H --> I["Dialog names the process;<br/>the start time is checked,<br/>so a recycled pid is never hit"]
    G --> E
```

## Which processes use this folder?

```mermaid
flowchart TD
    A["redline ~/code<br/>or Inspect in Redline from another app"] --> B["The folder shows as a chip<br/>next to the search field"]
    B --> C["Only the processes that run from it,<br/>work in it or hold a file open there,<br/>each with the reason"]
    C --> D["Select one › Files tab"]
    D --> E{"Done with it?"}
    E -- "yes" --> F["Process › Quit Process…"]
    E -- "no" --> G["Click the chip ✕:<br/>every process again"]
```

## What happened while I was away?

```mermaid
flowchart TD
    A["File › Record…"] --> B["Choose what to record;<br/>command lines only if you tick<br/>Include command lines"]
    B --> C["Leave it running"]
    C --> D["File › Stop Recording"]
    D --> E["File › Open Recording…"]
    E --> F["Play back: nothing reads or signals<br/>a live process"]
    F --> G["Export as CSV… or<br/>Export as JSON Lines…"]
```

## From a script or over SSH

```mermaid
flowchart LR
    A["redline-cli --sort memory --json"] --> B["Two samples, half a second apart"]
    B --> C["Table or JSON:<br/>never command lines unless --args"]
    D["ssh server redline-cli"] --> B
```

## In Patina

```mermaid
flowchart LR
    R["Redline: a process"] -- "Inspect in RustDU" --> D["RustDU scans the app,<br/>or its working folder"]
    R -- "Inspect in Hangar" --> H["Hangar opens the project<br/>its working folder belongs to"]
    X["RustDU, Hangar: a folder"] -- "Inspect in Redline" --> R2["Redline lists the processes<br/>using that folder"]
    I["Ignition: a running item"] -- "Inspect in Redline" --> R3["Redline on that process"]
    L["Relay: a connection or port"] -- "Inspect in Redline" --> R3
```
