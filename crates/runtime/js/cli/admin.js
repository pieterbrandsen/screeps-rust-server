(sandbox, call) => {
  const db = sandbox.storage.db;
  const utils = sandbox.utils || (sandbox.utils = {});
  const auth = sandbox.auth || (sandbox.auth = {});
  const help = (f, text) => { f._help = text; return f; };
  utils.getCPULimit = help(async (username) => {
    if (!username) return 'Username required';
    const user = await db.users.findOne({ usernameLower: username.toLowerCase() });
    if (!user) return 'Username not found';
    return `CPU limit is ${user.cpu} for user ${user.username}`;
  }, 'getCPULimit(username) - Get the CPU limit of a user');
  utils.setCPULimit = help(async (username, cpuLimit) => {
    if (!username) return 'Username required';
    if (!cpuLimit || cpuLimit <= 0) return 'Please set a value > 0';
    const user = await db.users.findOne({ usernameLower: username.toLowerCase() });
    if (!user) return 'Username not found';
    await db.users.update({ _id: user._id }, { $set: { cpu: cpuLimit, fixedCPU: cpuLimit } });
    return `Updated maximum cpu to ${cpuLimit} for user ${user.username}`;
  }, 'setCPULimit(username, cpuLimit) - Set a fixed CPU limit for a user');
  utils.resetCPULimit = help(async (username) => {
    if (!username) return 'Username required';
    const user = await db.users.findOne({ usernameLower: username.toLowerCase() });
    if (!user) return 'Username not found';
    await db.users.update({ _id: user._id }, { $set: { cpu: 100 }, $unset: { fixedCPU: true } });
    return `Reset maximum cpu to 100 for user ${user.username}`;
  }, 'resetCPULimit(username) - Reset the CPU limit of a user to 100');
  utils.getWhitelist = help(async () => call('ucs.whitelist'), 'getWhitelist() - Get the current whitelist object');
  utils.addWhitelistUser = help(async (user) => {
    call('ucs.whitelistAdd', [user]);
    return `${user.toLowerCase()} added to whitelist`;
  }, 'addWhitelistUser(username) - Add the given user to the whitelist');
  utils.removeWhitelistUser = help(async (user) => {
    call('ucs.whitelistRemove', [user]);
    return `${user.toLowerCase()} removed from whitelist`;
  }, 'removeWhitelistUser(username) - Remove the given user from the whitelist');
  utils.setShardName = help(async () => undefined, 'setShardName(value) - The shard name comes from <data>/ucs.json here');
  utils.removeBots = help(async () => 'screepsmod-auth removeUser() is not available', 'removeBots() Remove all bot users');
  auth.createAuthToken = help((username, description) => {
    if (!username) return 'Missing username';
    return db.users.findOne({ username }).then((user) => {
      if (!user) return 'No such user';
      const token = call('ucs.randomToken');
      const entry = { token, full: true, created: Date.now() };
      if (description) entry.description = description;
      const tokens = (Array.isArray(user.authTokens) ? user.authTokens : []).concat([entry]);
      return db.users.update({ _id: user._id }, { $set: { authTokens: tokens } }).then(() => token);
    });
  }, 'createAuthToken(username, description?) - Create a full auth token for the given user');
}
