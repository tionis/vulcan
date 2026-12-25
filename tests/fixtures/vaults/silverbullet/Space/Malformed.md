# Malformed

An unclosed ${directive here

<!--#lua query[[from index.tag "task"]] -->
* a baked section with no closing marker

[[x@y]] is read as text by SilverBullet, and [[$gone]] names no anchor.

```#task
name: shadows the built-in task tag
```
