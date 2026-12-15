const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');

const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = html.split('// workflow-layout:start\n')[1].split('\n// workflow-layout:end')[0];
const context = vm.createContext({});
vm.runInContext(source, context);
const {workflowLayers, workflowLayout, workflowApproval} = context;

const move = (from, to, title = `${from} to ${to}`, approval = null) => ({
  from: Array.isArray(from) ? from : [from], to, title, approval,
});
const workflow = (states, moves) => ({states, moves, initial: states[0], terminal: [], lock_states: []});
const measure = (text, kind) => text.length * (kind === 'state' ? 8 : 7);

test('ranks use the longest forward path and detect returns in every component', () => {
  const steps = workflow(['NEW', 'READY', 'COMPLETE', 'HOLD', 'REVIEW', 'DRAFT', 'RELEASED'], [
    move('NEW', 'COMPLETE'), move('NEW', 'READY'), move('READY', 'HOLD'), move('HOLD', 'COMPLETE'),
    move('COMPLETE', 'NEW'), move('NEW', 'REVIEW'), move('DRAFT', 'RELEASED'), move('RELEASED', 'DRAFT'),
  ]);
  const {ranks, edges} = workflowLayers(steps);
  assert.equal(ranks.findIndex(rank => rank.some(node => node.state === 'COMPLETE')), 3);
  assert.equal(ranks.findIndex(rank => rank.some(node => node.state === 'HOLD')), 2);
  assert.equal(ranks.findIndex(rank => rank.some(node => node.state === 'REVIEW')), 1);
  assert.deepEqual(Array.from(edges.filter(edge => edge.back), edge => edge.move.title), [
    'COMPLETE to NEW', 'RELEASED to DRAFT',
  ]);
});

test('three sources collapse to one exit while each source keeps its own approval', () => {
  const exit = move(['NEW', 'READY', 'HOLD'], 'COMPLETE', 'Complete', {from: ['HOLD']});
  const steps = workflow(['NEW', 'READY', 'HOLD', 'COMPLETE'], [move('NEW', 'READY'), move('READY', 'HOLD'), exit]);
  const graph = workflowLayers(steps);
  const collapsed = graph.edges.filter(edge => edge.move === exit);
  assert.equal(collapsed.length, 1);
  assert.equal(collapsed[0].shared, true);
  assert.deepEqual(Array.from(collapsed[0].sources, node => node.state), exit.from);
  assert.equal(collapsed[0].approval, true);
  assert.equal(workflowApproval(exit, 'NEW'), false);
  assert.equal(workflowApproval(exit, 'HOLD'), true);
  assert.equal(workflowApproval({...exit, approval: {}}, 'NEW'), true);
});

const dense = workflow([
  'NEW', 'AWAITING_DOCUMENTATION', 'QUEUE', 'REVIEW', 'APPROVAL', 'REVISION', 'VERIFICATION', 'COMPLETE', 'ARCHIVED',
], [
  move('NEW', 'AWAITING_DOCUMENTATION', 'Ask for information'), move('NEW', 'QUEUE', 'Queue for review'),
  move('AWAITING_DOCUMENTATION', 'REVIEW', 'Information received'), move('QUEUE', 'REVIEW', 'Start the review'),
  move('REVIEW', 'APPROVAL', 'Request approval'), move('REVIEW', 'REVISION', 'Request a revision'),
  move('APPROVAL', 'VERIFICATION', 'Approve changes', {}), move('REVISION', 'VERIFICATION', 'Submit corrected information'),
  move('VERIFICATION', 'COMPLETE', 'Finish verification'), move('COMPLETE', 'ARCHIVED', 'Archive completed work'),
  move('COMPLETE', 'REVIEW', 'Reopen for further review'), move('VERIFICATION', 'REVISION', 'Return incomplete work'),
  move('APPROVAL', 'QUEUE', 'Return to the queue for review'), move('REVIEW', 'REVIEW', 'Repeat review'),
  move(['NEW', 'AWAITING_DOCUMENTATION', 'QUEUE', 'REVISION'], 'ARCHIVED', 'Archive early'),
]);
dense.terminal = ['ARCHIVED'];
dense.lock_terminal = true;
dense.lock_states = ['APPROVAL'];

test('orientation follows the viewport and the card uses a 0.7 scale floor', () => {
  const graph = workflowLayers(dense);
  const desktop = workflowLayout(dense, graph, 900, 1280, measure);
  const phone = workflowLayout(dense, graph, 330, 390, measure);
  assert.equal(desktop.vertical, false);
  assert.equal(phone.vertical, true);
  assert.equal(workflowLayout(dense, graph, 600, 700, measure).vertical, false);
  assert.equal(workflowLayout(dense, graph, 600, 699, measure).vertical, true);
  assert.equal(workflowLayout(dense, graph, 100, 390, measure).scale, .7);
  for (const [layout, axis] of [[desktop, 'x'], [phone, 'y']]) {
    const first = layout.nodes.find(node => node.state === 'NEW');
    const last = layout.nodes.find(node => node.state === 'ARCHIVED');
    assert.ok(first.box[axis] < last.box[axis]);
    assert.ok(layout.edges.filter(edge => edge.route === 'return').length >= 3);
  }
});

const overlaps = (a, b) => a.x < b.x + b.width && a.x + a.width > b.x && a.y < b.y + b.height && a.y + a.height > b.y;

const review = workflow([
  'DRAFT', 'PENDING_APPROVAL', 'PENDING_EXTRA_APPROVAL', 'APPROVED', 'ISSUED',
  'ACCEPTED', 'DECLINED', 'EXPIRED', 'WITHDRAWN',
], [
  move('DRAFT', 'PENDING_APPROVAL', 'Submit for approval'),
  move('PENDING_APPROVAL', 'APPROVED', 'Approve', {}),
  move('PENDING_APPROVAL', 'PENDING_EXTRA_APPROVAL', 'Approve', {}),
  move('PENDING_EXTRA_APPROVAL', 'APPROVED', 'Approve (second approval)', {}),
  move('PENDING_EXTRA_APPROVAL', 'DRAFT', 'Send back', {}),
  move('PENDING_APPROVAL', 'DRAFT', 'Send back', {}),
  move('APPROVED', 'ISSUED', 'Issue'),
  move(['ISSUED', 'DECLINED', 'EXPIRED'], 'DRAFT', 'Revise'),
  move('APPROVED', 'DRAFT', 'Revise'),
  move('ISSUED', 'ACCEPTED', 'Accept'),
  move('ISSUED', 'DECLINED', 'Decline'),
  move('ISSUED', 'EXPIRED', 'Expire'),
  move(['DRAFT', 'PENDING_APPROVAL', 'PENDING_EXTRA_APPROVAL', 'APPROVED', 'ISSUED'], 'WITHDRAWN', 'Withdraw'),
]);
review.terminal = ['ACCEPTED', 'WITHDRAWN'];
review.lock_terminal = true;
review.lock_states = ['PENDING_APPROVAL', 'PENDING_EXTRA_APPROVAL', 'APPROVED', 'ISSUED', 'DECLINED', 'EXPIRED'];

test('the nine-state review workflow fits both cards and shared exit chips use their target ranks', () => {
  const graph = workflowLayers(review);
  const withoutChips = {...graph, edges: graph.edges.filter(edge => !edge.shared)};
  for (const [width, viewport] of [[976, 1280], [338, 390]]) {
    const layout = workflowLayout(review, graph, width, viewport, measure);
    const base = workflowLayout(review, withoutChips, width, viewport, measure);
    assert.ok(layout.width <= width / .7, `${layout.width}px layout for ${width}px card`);
    assert.equal(layout.width, base.width, 'shared chips add no width');
    assert.equal(layout.nodes.length, review.states.length);
    assert.deepEqual(Array.from(layout.nodes, node => node.rank), Array.from(base.nodes, node => node.rank));
    const shared = layout.edges.filter(edge => edge.shared);
    assert.equal(shared.length, 2);
    for (const edge of shared) {
      const {box} = edge.to;
      const {hit} = edge;
      const [x, y] = edge.points.at(-1);
      assert.ok(hit.x >= 0 && hit.y >= 0 && hit.x + hit.width <= layout.width && hit.y + hit.height <= layout.height);
      if (layout.vertical) {
        assert.ok(hit.x + hit.width <= box.x);
        assert.equal(x, box.x);
        assert.equal(y, box.y + box.height / 2);
      } else {
        assert.ok(hit.y + hit.height <= box.y);
        assert.equal(x, box.x + box.width / 2);
        assert.equal(y, box.y);
      }
      assert.equal(edge.points.length, 2, 'one short arrow joins the chip to its target');
      assert.ok(!layout.nodes.some(node => overlaps(hit, node.box)));
      assert.ok(!layout.edges.some(other => other !== edge && overlaps(hit, other.hit)));
    }
  }
});

test('nine-state diagrams keep labels, tap targets, states and paths within bounds in both directions', () => {
  for (const [width, viewport] of [[930, 1280], [610, 780], [350, 390], [260, 320]]) {
    const layout = workflowLayout(dense, workflowLayers(dense), width, viewport, measure);
    const inside = ({x, y, width, height}) => x >= 0 && y >= 0 && x + width <= layout.width && y + height <= layout.height;
    const boxes = layout.nodes.map(node => node.box);
    const labels = layout.edges.map(edge => edge.label);
    const hits = layout.edges.map(edge => edge.hit);
    const suffix = `at ${viewport} viewport, ${width} card width`;
    assert.equal(boxes.length, 9);
    for (const [index, hit] of hits.entries()) {
      assert.ok(hit.width * layout.scale >= 44 && hit.height * layout.scale >= 44, `undersized hit target ${index} ${suffix}`);
      assert.ok(inside(hit), `clipped hit target ${index} ${suffix}`);
      assert.ok(!boxes.some(box => overlaps(hit, box)), `hit target overlaps a state ${index} ${suffix}`);
    }
    for (const [index, label] of labels.entries()) {
      assert.ok(inside(label), `clipped label ${index} ${suffix}`);
      assert.ok(!labels.slice(index + 1).some(other => overlaps(label, other)), `overlapping labels ${index} ${suffix}`);
      assert.ok(!boxes.some(box => overlaps(label, box)), `label overlaps a state ${index} ${suffix}`);
    }
    for (const box of boxes) assert.ok(inside(box), `clipped state ${suffix}`);
    for (const edge of layout.edges) {
      for (const [index, [x, y]] of edge.points.entries()) {
        assert.ok(inside({x, y, width: 0, height: 0}), `clipped path ${edge.move.title} ${suffix}`);
        assert.ok(index === 0 || edge.points[index - 1][0] === x || edge.points[index - 1][1] === y,
          `non-orthogonal path ${edge.move.title} ${suffix}`);
      }
    }
  }
});
