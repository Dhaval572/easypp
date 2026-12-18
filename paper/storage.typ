// Axis values come from the retained, pre-execution submission trees.
#let data = json("eval/hpc/storage.json").series
#let series(policy, mib: 16) = data.find(s => s.policy == policy and s.dataset_mib == mib).samples
#let size(row) = row.unique_bytes / calc.pow(2, 20)

#let storage-plot = layout(page => {
  let width = page.width - 144pt
  let height = 114pt
  let x(i) = 30pt + width * (i - 1) / 7
  let y(v) = 12pt + height * (1 - v / 130)
  set text(size: 9pt)
  block(width: 100%, height: height + 49pt, {
    for tick in (0, 32, 64, 96, 128) {
      place(top + left, dy: y(tick) - 6pt, box(width: 23pt, align(right, str(tick))))
      place(top + left, line(start: (x(1), y(tick)), end: (x(8), y(tick)), stroke: .45pt + luma(195)))
    }
    for i in range(1, 9) {
      place(top + left, dx: x(i) - 3pt, dy: y(0) + 6pt, str(i))
    }
    place(top + left, dx: x(4) - 7pt, dy: y(0) + 21pt, [Submissions])
    for (policy, name, color, dash) in (
      ("copy", "Full copies", rgb("#9d461b"), "solid"),
      ("easypp", "easypp", rgb("#154b80"), "solid"),
      ("link", "rsync", rgb("#10624c"), "dashed"),
      ("live", "Live tree", luma(90), "dotted"),
    ) {
      let rows = series(policy)
      for (a, b) in rows.slice(0, -1).zip(rows.slice(1)) {
        place(top + left, line(start: (x(a.submissions), y(size(a))),
          end: (x(b.submissions), y(size(b))), stroke: (paint: color, thickness: 1.25pt, dash: dash)))
      }
      for row in rows {
        place(top + left, dx: x(row.submissions) - 2pt, dy: y(size(row)) - 2pt,
          circle(radius: 2pt, fill: color))
      }
      let last = size(rows.last())
      place(top + left, dx: x(8) + 8pt, dy: y(last) - 6pt,
        text(fill: color, weight: "semibold")[#name · #calc.round(last, digits: 1) MiB])
    }
  })
})
