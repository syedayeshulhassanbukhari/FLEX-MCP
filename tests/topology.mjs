// Part of parity.mjs: routing with playtest clients, a second place and a multiplayer group.
import path from 'node:path';

export async function topology({ call, join, http, results, outDir }) {
  const post = (route, body) => http(route, { method: 'POST', body: JSON.stringify(body) });
  const all = async (phase, calls) => { for (const [name, args] of calls) results[`${phase}: ${name} ${JSON.stringify(args)}`] = await call(name, args); };
  const move = { action: 'move', x: 1, y: 2 };

  // A solo playtest: clients have no socket and speak through the server peer.
  const viaServer = { transportPeerId: 'peer:server' };
  await join('client a', 'peer:ca', 'client', viaServer);
  await join('client b', 'peer:cb', 'client', viaServer);
  await join('client a again', 'peer:ca', 'client', viaServer);
  await join('client without server', 'peer:cz', 'client', { transportPeerId: 'peer:none' });
  await join('unknown role', 'peer:cy', 'spectator');
  await join('client as transport', 'peer:cx', 'client');
  await join('peer that moved', 'peer:edit', 'edit', { instanceId: 'instance:other' });
  await join('empty group', 'peer:g', 'edit', { multiplayerGroupId: '' });
  results['ready without fields'] = await post('/ready', { peerId: 'x', placeId: '1' });
  await all('solo', [
    ['get_connected_instances', {}], ['eval_client_runtime', { code: 'x' }], ['eval_client_runtime', { code: 'x', target: 'client-2' }],
    ['get_memory_breakdown', {}], ['get_runtime_logs', {}], ['breakpoints', { action: 'list', target: 'client-1' }], ['capture_script_profiler', { target: 'client-2' }],
    ['execute_luau', { code: 'x', target: 'all' }], ['simulate_mouse_input', move], ['simulate_keyboard_input', { text: '', target: 'client-2' }],
    ['selection', { action: 'view' }], ['selection', { action: 'get' }],
  ]);

  await join('second place', 'peer:e2', 'edit', { instanceId: 'instance:two', placeId: 2, placeName: 'Two', placeKey: 'k' });
  const one = { instance_id: 'instance:abc' }, two = { instance_id: 'instance:two' };
  await all('two places', [
    ['get_connected_instances', {}], ['get_place_info', {}], ['execute_luau', { code: 'x', target: 'server' }], ['get_place_info', two],
    ['execute_luau', { code: 'x', target: 'server', ...two }], ['get_runtime_logs', {}], ['get_runtime_logs', two], ['get_memory_breakdown', one],
    ['simulate_mouse_input', move], ['simulate_mouse_input', { ...move, ...two }], ['simulate_mouse_input', { ...move, ...one }],
  ]);

  // A multiplayer test: every peer runs in its own Studio process.
  results['create group'] = await post('/create-multiplayer-group', { groupId: 'g1', controllerInstanceId: 'instance:two' });
  results['create group without id'] = await post('/create-multiplayer-group', {});
  const inGroup = (instance, more) => ({ instanceId: `instance:${instance}`, multiplayerGroupId: 'g1', ...more });
  await join('group server', 'peer:gs', 'server', inGroup('gs'));
  await join('group client', 'peer:gc', 'client', inGroup('gc', { transportPeerId: 'peer:gs' }));
  await join('group client 2', 'peer:gd', 'client', inGroup('gd', { transportPeerId: 'peer:gs' }));
  await join('second group server', 'peer:gt', 'server', inGroup('gt'));
  await join('ambiguous name', 'peer:al', 'edit', { instanceId: 'instance:gs-server' });
  const gs = { instance_id: 'instance:gs-server' }, gc = { instance_id: 'instance:gc-client-1' }, gd = { instance_id: 'instance:gd' };
  await all('group', [
    ['get_connected_instances', {}], ['execute_luau', { code: 'x', ...gs }], ['execute_luau', { code: 'x', ...gc }], ['execute_luau', { code: 'x', target: 'client-2', ...gc }],
    ['execute_luau', { code: 'x', target: 'client-7', ...gc }], ['execute_luau', { code: 'x', target: 'client-2', ...two }], ['get_place_info', gc],
    ['eval_client_runtime', { code: 'x', ...gd }], ['eval_client_runtime', { code: 'x', ...gs }], ['eval_server_runtime', { code: 'x', ...gc }],
    ['get_memory_breakdown', gs], ['get_memory_breakdown', two], ['get_scene_analysis', { target: 'all', ...gc }], ['breakpoints', { action: 'list', ...gc }], ['capture_script_profiler', gd],
    ['simulate_mouse_input', { ...move, ...gd }], ['simulate_mouse_input', { ...move, target: 'client-1', ...gd }], ['selection', { action: 'view', ...gc }],
    ['get_runtime_logs', { multiplayer_group_id: 'g1' }], ['get_runtime_logs', { multiplayer_group_id: 'g1', tail: 1, cursor_by_instance: { 'instance:gs': 'bad' } }],
    ['get_runtime_logs', { multiplayer_group_id: 'g1', cursor: 'x' }], ['get_runtime_logs', gc], ['export_rbxm', { instance_paths: ['game.A'], output_path: path.join(outDir, 'g.rbxm'), ...gs }],
  ]);
  results.topology = (await http('/topology')).body;
  const { peers, instances, peerCount, instanceCount } = (await http('/health', {}, false)).body;
  results.health = { peers, instances, peerCount, instanceCount };

  results['remove group in use'] = await post('/remove-multiplayer-group', { groupId: 'g1' });
  results['server leaves'] = await post('/disconnect', { peerId: 'peer:gs' });
  await all('server left', [['get_connected_instances', {}]]);
  results['unregister place'] = await post('/unregister-instance-id', { instanceId: 'instance:two' });
  results['unregister nothing'] = await post('/unregister-instance-id', {});
  await all('place left', [['get_connected_instances', {}]]);
  results['remove unknown group'] = await post('/remove-multiplayer-group', { groupId: 'g1' });
}
