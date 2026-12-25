---
tags: [index]
share:
  uri: https://sb.example/Index
---
# Index

Nested paths and duplicate names: [[Notes]] is the root page (an exact path from the
space root wins), [[notes]] is a case variant SilverBullet ranks by proximity, and
[[Projects/Alpha/Notes]] names the nested one. [[Café]] and [[café]] are a Unicode and
case conflict. [Relative](Projects/Alpha/Plan.md) is a Markdown link.

Anchors: [[$launch]] reaches whichever page declares `$launch`; [[Projects/Alpha/Plan$launch]]
names it in one page; [[Projects/Alpha/Plan#Milestones]], [[Projects/Alpha/Plan@L3C1]],
and [[Projects/Alpha/Plan@12]] name a header and positions. [[^Library/Std/Config]] is a
caret link to SilverBullet's own pages.

Transclusions: ![[files/diagram.png]] and ![[Projects/Alpha/Plan#Milestones]].

Mixed syntax: %% stays text here %%, $5 and $10 are not math, and [[Notes|an alias]].

Page variables: ${owner = "Pete"} ${local secret = 42} and output ${owner}.
Queries hold no links: ${query[[from p = index.tag "page" where p.name == "Ghost"]]}
