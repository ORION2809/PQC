#!/usr/bin/env python3
"""Tries hosting/oracle-machine.py against a stand-in for Oracle's cloud.

    pip install -r hosting/oracle-requirements.txt && python3 tests/oracle_machine.py

A fresh account gets exactly the free things and no copies of the disk, a second run changes nothing,
anything that would cost money stops it, a machine that Oracle stopped is started, a disk that was left
behind is used again, no room in one availability domain means the next one, the small AMD machine
comes only when asked for and only after the Arm machine's wait, and --plan makes nothing.
"""

import base64
import importlib.util
import io
import sys
import tempfile
from collections import defaultdict
from contextlib import redirect_stdout
from pathlib import Path

import oci
from oci.core import models as core
from oci.identity import models as identity
from oci.response import Response

here = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("oracle_machine", here.parent / "hosting" / "oracle-machine.py")
om = importlib.util.module_from_spec(spec)
spec.loader.exec_module(om)
om.time.sleep = lambda seconds: None


def answer(data):
    return Response(200, {}, data, None)


class Account:
    """One account, with everything that the script asks for. Lists filter by what they are asked;
    things that are being made are ready at the next look."""

    def __init__(self, domains=("AD-1", "AD-2"), room=("AD-1", "AD-2"), home="eu-frankfurt-1", small_room=None):
        self.tenancy = "ocid1.tenancy.oc1..root"
        self.domains, self.room, self.home = domains, set(room), home
        self.small_room = set(domains if small_room is None else small_room)
        self.things = defaultdict(list)
        self.counter = 0
        self.throttle = 0
        self.launches = []
        self.updates = []
        self.identity, self.network, self.compute, self.storage = Identity(self), Network(self), Compute(self), Storage(self)

    def cloud(self, plan=False, region=None):
        return om.Cloud(self.identity, self.network, self.compute, self.storage, self.tenancy, region or self.home, plan)

    def new(self, kind, model, **fields):
        self.counter += 1
        fields.setdefault("id", f"ocid1.{kind}.oc1..{self.counter}")
        thing = model(**fields)
        self.things[kind].append(thing)
        return thing

    def pick(self, kind, **where):
        return [t for t in self.things[kind] if all(getattr(t, k) == v for k, v in where.items() if v is not None)]

    def one(self, kind, id):
        return next(t for t in self.things[kind] if t.id == id)

    def count(self):
        return {kind: len(things) for kind, things in self.things.items() if things}

    def another_machine(self, ocpus, memory, compartment=None):
        return self.new(
            "instance",
            core.Instance,
            display_name="something-else",
            shape=om.SHAPE,
            shape_config=core.InstanceShapeConfig(ocpus=ocpus, memory_in_gbs=memory),
            lifecycle_state="RUNNING",
            availability_domain="AD-1",
            compartment_id=compartment or self.tenancy,
        )

    def another_small_machine(self, compartment=None):
        return self.new(
            "instance", core.Instance, display_name="tiny", shape=om.SMALL_SHAPE,
            shape_config=core.InstanceShapeConfig(ocpus=1, memory_in_gbs=1), lifecycle_state="RUNNING",
            availability_domain="AD-1", compartment_id=compartment or self.tenancy,
        )

    def another_disk(self, gb, compartment=None):
        return self.new(
            "bootvolume", core.BootVolume, display_name="other", size_in_gbs=gb, lifecycle_state="AVAILABLE",
            availability_domain="AD-1", compartment_id=compartment or self.tenancy,
        )


class Identity:
    def __init__(self, a):
        self.a = a

    def list_region_subscriptions(self, tenancy, **kw):
        return answer([
            identity.RegionSubscription(region_name=self.a.home, region_key="FRA", is_home_region=True, status="READY"),
            identity.RegionSubscription(region_name="us-phoenix-1", region_key="PHX", is_home_region=False, status="READY"),
        ])

    def list_compartments(self, tenancy, **kw):
        return answer(self.a.pick("compartment"))

    def create_compartment(self, d, **kw):
        return answer(self.a.new("compartment", identity.Compartment, name=d.name, compartment_id=d.compartment_id, lifecycle_state="ACTIVE"))

    def list_availability_domains(self, compartment, **kw):
        return answer([identity.AvailabilityDomain(name=d) for d in self.a.domains])


class Network:
    def __init__(self, a):
        self.a = a

    def list_vcns(self, compartment, display_name=None, **kw):
        return answer(self.a.pick("vcn", compartment_id=compartment, display_name=display_name))

    def create_vcn(self, d, **kw):
        routes = self.a.new("routetable", core.RouteTable, route_rules=[], compartment_id=d.compartment_id)
        # Oracle's own first rules: SSH and some ICMP.
        rules = self.a.new(
            "securitylist",
            core.SecurityList,
            compartment_id=d.compartment_id,
            ingress_security_rules=[
                core.IngressSecurityRule(protocol="6", source="0.0.0.0/0", tcp_options=core.TcpOptions(destination_port_range=core.PortRange(min=22, max=22))),
                core.IngressSecurityRule(protocol="1", source="0.0.0.0/0", icmp_options=core.IcmpOptions(type=3, code=4)),
                core.IngressSecurityRule(protocol="1", source="10.0.0.0/16", icmp_options=core.IcmpOptions(type=3)),
            ],
            egress_security_rules=[core.EgressSecurityRule(protocol="all", destination="0.0.0.0/0")],
        )
        return answer(self.a.new(
            "vcn", core.Vcn, display_name=d.display_name, cidr_blocks=d.cidr_blocks, compartment_id=d.compartment_id,
            lifecycle_state="PROVISIONING", default_route_table_id=routes.id, default_security_list_id=rules.id,
        ))

    def get_vcn(self, id, **kw):
        vcn = self.a.one("vcn", id)
        vcn.lifecycle_state = "AVAILABLE"
        return answer(vcn)

    def list_internet_gateways(self, compartment, vcn_id=None, **kw):
        return answer(self.a.pick("gateway", compartment_id=compartment, vcn_id=vcn_id))

    def create_internet_gateway(self, d, **kw):
        return answer(self.a.new("gateway", core.InternetGateway, compartment_id=d.compartment_id, vcn_id=d.vcn_id, lifecycle_state="AVAILABLE", is_enabled=d.is_enabled))

    def get_route_table(self, id, **kw):
        return answer(self.a.one("routetable", id))

    def update_route_table(self, id, d, **kw):
        self.a.updates.append("routes")
        self.a.one("routetable", id).route_rules = d.route_rules
        return answer(self.a.one("routetable", id))

    def get_security_list(self, id, **kw):
        return answer(self.a.one("securitylist", id))

    def update_security_list(self, id, d, **kw):
        self.a.updates.append("doors")
        rules = self.a.one("securitylist", id)
        rules.ingress_security_rules, rules.egress_security_rules = d.ingress_security_rules, d.egress_security_rules
        return answer(rules)

    def list_subnets(self, compartment, vcn_id=None, **kw):
        return answer(self.a.pick("subnet", compartment_id=compartment, vcn_id=vcn_id))

    def create_subnet(self, d, **kw):
        return answer(self.a.new(
            "subnet", core.Subnet, compartment_id=d.compartment_id, vcn_id=d.vcn_id, display_name=d.display_name, cidr_block=d.cidr_block,
            lifecycle_state="PROVISIONING", prohibit_public_ip_on_vnic=d.prohibit_public_ip_on_vnic, security_list_ids=d.security_list_ids,
            route_table_id=d.route_table_id,
        ))

    def get_subnet(self, id, **kw):
        subnet = self.a.one("subnet", id)
        subnet.lifecycle_state = "AVAILABLE"
        return answer(subnet)

    def list_public_ips(self, scope, compartment, lifetime=None, **kw):
        return answer(self.a.pick("publicip", compartment_id=compartment, lifetime=lifetime))

    def create_public_ip(self, d, **kw):
        return answer(self.a.new("publicip", core.PublicIp, compartment_id=d.compartment_id, display_name=d.display_name, lifetime=d.lifetime, lifecycle_state="PROVISIONING"))

    def get_public_ip(self, id, **kw):
        ip = self.a.one("publicip", id)
        if ip.lifecycle_state == "PROVISIONING":
            ip.lifecycle_state, ip.ip_address = "UNASSIGNED", "203.0.113.7"
        elif ip.lifecycle_state == "ASSIGNING":
            ip.lifecycle_state = "ASSIGNED"
        return answer(ip)

    def update_public_ip(self, id, d, **kw):
        self.a.updates.append("address")
        ip = self.a.one("publicip", id)
        ip.private_ip_id, ip.lifecycle_state = d.private_ip_id, "ASSIGNING"
        return answer(ip)

    def list_private_ips(self, vnic_id=None, **kw):
        return answer(self.a.pick("privateip", vnic_id=vnic_id))


class Compute:
    def __init__(self, a):
        self.a = a

    def list_instances(self, compartment, **kw):
        return answer(self.a.pick("instance", compartment_id=compartment))

    def get_instance(self, id, **kw):
        machine = self.a.one("instance", id)
        if machine.lifecycle_state in ("PROVISIONING", "STARTING"):
            machine.lifecycle_state = "RUNNING"
        return answer(machine)

    def instance_action(self, id, action, **kw):
        assert action == "START"
        self.a.updates.append("start")
        self.a.one("instance", id).lifecycle_state = "STARTING"
        return answer(self.a.one("instance", id))

    def launch_instance(self, d, **kw):
        if self.a.throttle > 0:
            self.a.throttle -= 1
            raise oci.exceptions.ServiceError(429, "TooManyRequests", {}, "Too many requests for the tenant")
        room = self.a.small_room if d.shape == om.SMALL_SHAPE else self.a.room
        if d.availability_domain not in room:
            raise oci.exceptions.ServiceError(500, "InternalError", {}, "Out of host capacity.")
        self.a.launches.append(d)
        size = d.shape_config or core.LaunchInstanceShapeConfigDetails(ocpus=1, memory_in_gbs=1)
        machine = self.a.new(
            "instance", core.Instance, display_name=d.display_name, shape=d.shape, compartment_id=d.compartment_id,
            shape_config=core.InstanceShapeConfig(ocpus=size.ocpus, memory_in_gbs=size.memory_in_gbs),
            availability_domain=d.availability_domain, lifecycle_state="PROVISIONING", freeform_tags=d.freeform_tags, metadata=d.metadata,
        )
        vnic_id = f"ocid1.vnic.oc1..{machine.id[-1]}"
        self.a.new("vnicattachment", core.VnicAttachment, instance_id=machine.id, vnic_id=vnic_id, lifecycle_state="ATTACHED", compartment_id=d.compartment_id)
        self.a.new("privateip", core.PrivateIp, vnic_id=vnic_id, is_primary=True, ip_address="10.0.0.5")
        if d.source_details.source_type == "bootVolume":
            disk = self.a.one("bootvolume", d.source_details.boot_volume_id)
        else:
            disk = self.a.new(
                "bootvolume", core.BootVolume, display_name=f"{d.display_name} (Boot Volume)", size_in_gbs=d.source_details.boot_volume_size_in_gbs,
                vpus_per_gb=d.source_details.boot_volume_vpus_per_gb, image_id=d.source_details.image_id, lifecycle_state="AVAILABLE",
                availability_domain=d.availability_domain, compartment_id=d.compartment_id,
            )
        self.a.new("bootattachment", core.BootVolumeAttachment, instance_id=machine.id, boot_volume_id=disk.id, lifecycle_state="ATTACHED",
                   availability_domain=d.availability_domain, compartment_id=d.compartment_id)
        return answer(machine)

    def list_vnic_attachments(self, compartment, instance_id=None, **kw):
        return answer(self.a.pick("vnicattachment", compartment_id=compartment, instance_id=instance_id))

    def list_boot_volume_attachments(self, domain, compartment, instance_id=None, boot_volume_id=None, **kw):
        return answer(self.a.pick("bootattachment", availability_domain=domain, compartment_id=compartment, instance_id=instance_id, boot_volume_id=boot_volume_id))

    images = [
        core.Image(id="ocid1.image.oc1..new", display_name="Canonical-Ubuntu-24.04-aarch64-2026.12.01-0", lifecycle_state="AVAILABLE"),
        core.Image(id="ocid1.image.oc1..small", display_name="Canonical-Ubuntu-24.04-Minimal-aarch64-2026.12.01-0", lifecycle_state="AVAILABLE"),
        core.Image(id="ocid1.image.oc1..old", display_name="Canonical-Ubuntu-24.04-aarch64-2026.11.01-0", lifecycle_state="AVAILABLE"),
        core.Image(id="ocid1.image.oc1..amd", display_name="Canonical-Ubuntu-24.04-2026.12.01-0", lifecycle_state="AVAILABLE"),
        core.Image(id="ocid1.image.oc1..amdsmall", display_name="Canonical-Ubuntu-24.04-Minimal-2026.12.01-0", lifecycle_state="AVAILABLE"),
    ]

    def list_images(self, compartment, shape=None, **kw):
        # Oracle only lists the images that fit the shape asked for.
        arm = shape != om.SMALL_SHAPE
        return answer([i for i in self.images if ("aarch64" in i.display_name) == arm])

    def get_image(self, id, **kw):
        return answer(next(i for i in self.images if i.id == id))


class Storage:
    def __init__(self, a):
        self.a = a

    def list_boot_volumes(self, availability_domain=None, compartment_id=None, **kw):
        return answer(self.a.pick("bootvolume", availability_domain=availability_domain, compartment_id=compartment_id))

    def get_boot_volume(self, id, **kw):
        return answer(self.a.one("bootvolume", id))

    def list_volumes(self, compartment_id=None, **kw):
        return answer(self.a.pick("volume", compartment_id=compartment_id))

    def list_boot_volume_backups(self, compartment, **kw):
        return answer(self.a.pick("bootbackup", compartment_id=compartment))

    def list_volume_backups(self, compartment, **kw):
        return answer(self.a.pick("backup", compartment_id=compartment))

    def list_volume_backup_policies(self, compartment_id=None, **kw):
        return answer(self.a.pick("policy", compartment_id=compartment_id))

    def create_volume_backup_policy(self, d, **kw):
        return answer(self.a.new("policy", core.VolumeBackupPolicy, compartment_id=d.compartment_id, display_name=d.display_name, schedules=d.schedules))

    def get_volume_backup_policy_asset_assignment(self, asset_id, **kw):
        return answer(self.a.pick("assignment", asset_id=asset_id))

    def create_volume_backup_policy_assignment(self, d, **kw):
        return answer(self.a.new("assignment", core.VolumeBackupPolicyAssignment, asset_id=d.asset_id, policy_id=d.policy_id))


def run(account, env=None, plan=False, region=None):
    """Runs the script and gives back its exit code, what it said and what it told GitHub."""
    env = {"NACRE_LETSENCRYPT_TERMS": "yes", **(env or {})}
    with tempfile.NamedTemporaryFile("r", suffix=".out") as out:
        env["GITHUB_OUTPUT"] = out.name
        said = io.StringIO()
        with redirect_stdout(said):
            code = om.main(["--plan"] if plan else [], cloud=account.cloud(plan, region), env=env)
        told = dict(line.split("=", 1) for line in Path(out.name).read_text().splitlines())
    return code, said.getvalue(), told


def ports(account):
    rules = account.things["securitylist"][0].ingress_security_rules
    return {om.rule_key(r)[3][0] for r in rules if om.rule_key(r)[3]}


def is_(got, want, what):
    assert got == want, f"{what}: {got!r} instead of {want!r}"
    print("ok  ", what)


def a_fresh_account():
    a = Account()
    code, said, told = run(a)
    is_(code, 0, "a fresh account goes through")
    is_(len(a.launches), 1, "one machine is made")
    d = a.launches[0]
    is_((d.shape, d.shape_config.ocpus, d.shape_config.memory_in_gbs), (om.SHAPE, 2, 12), "it is the free Arm machine")
    is_((d.source_details.boot_volume_size_in_gbs, d.source_details.boot_volume_vpus_per_gb, d.source_details.image_id), (150, 10, "ocid1.image.oc1..new"), "with the free disk and the newest Ubuntu")
    is_(d.create_vnic_details.assign_public_ip, False, "no second, passing address")
    is_((d.agent_config.is_management_disabled, d.instance_options.are_legacy_imds_endpoints_disabled), (True, True), "nothing outside can run commands on it, and only the newer metadata service")
    script = base64.b64decode(d.metadata["user_data"]).decode()
    assert "\nterms=yes\n" in script and "\nip=203.0.113.7\n" in script and "\nname=\n" in script, script[:400]
    is_("ssh_authorized_keys" in d.metadata, False, "no SSH key, since none was given")
    is_(ports(a), {80, 443, 7881, 3478, 7882}, "the doors of docs/HOSTING.md, and not SSH")
    routes = a.things["routetable"][0].route_rules
    is_([(r.destination, r.network_entity_id) for r in routes], [("0.0.0.0/0", a.things["gateway"][0].id)], "a route to the internet")
    ip = a.things["publicip"][0]
    is_((ip.lifetime, ip.lifecycle_state, ip.private_ip_id), ("RESERVED", "ASSIGNED", a.things["privateip"][0].id), "the reserved address is on the machine")
    is_(told, {"address": "203-0-113-7.sslip.io", "ip": "203.0.113.7", "machine": "running"}, "GitHub learns the address")
    is_((a.things["policy"], a.things["assignment"]), ([], []), "no copies of the whole disk: they would bring deleted messages back")
    is_(a.things["compartment"][0].name, "nacre", "all in a compartment of its own")
    assert "Ready. In the app, enter 203-0-113-7.sslip.io" in said, said
    return a


def a_second_run(a):
    before = a.count()
    code, said, told = run(a)
    is_(code, 0, "a second run goes through")
    is_(a.count(), before, "and makes nothing")
    is_(a.updates, ["routes", "doors", "address"], "and changes nothing: only the first run did")
    is_(told["machine"], "running", "the machine still runs")


def an_ssh_key(a):
    code, said, told = run(a, {"NACRE_SSH_KEY": "ssh-ed25519 AAAA someone"})
    is_((code, 22 in ports(a)), (0, True), "a key opens the door for SSH")
    run(a)
    is_(22 in ports(a), False, "and without it, it shuts again")


def a_stopped_machine(a):
    a.things["instance"][0].lifecycle_state = "STOPPED"
    code, said, told = run(a)
    is_((code, a.things["instance"][0].lifecycle_state, told["machine"]), (0, "RUNNING", "running"), "a machine that Oracle stopped is started again")
    assert "was stopped, starting it" in said


def a_plan():
    a = Account()
    code, said, told = run(a, plan=True)
    is_((code, a.count(), a.launches), (0, {}, []), "a plan makes nothing")
    assert "would be made" in said and "That was the plan" in said, said
    is_(told["machine"], "planned", "and says so")
    b = a_fresh_account()
    before = b.count()
    code, said, told = run(b, plan=True)
    is_((code, b.count()), (0, before), "a plan over a finished account makes nothing either")


def another_arm_machine():
    a = Account()
    a.another_machine(1, 6)
    code, said, told = run(a)
    is_((code, a.launches), (1, []), "another Arm machine in the account: no second one, it would cost money")
    assert "Another Arm machine uses 1 processors and 6 GB" in said, said


def too_much_disk():
    a = Account()
    a.another_disk(60)
    code, said, told = run(a)
    is_((code, a.launches), (1, []), "150 GB on top of 60 GB would pass the free 200: stops")
    code, said, told = run(a, {"NACRE_DISK_GB": "140"})
    is_((code, a.launches[0].source_details.boot_volume_size_in_gbs), (0, 140), "a smaller disk fits")


def the_wrong_region():
    a = Account()
    code, said, told = run(a, region="us-phoenix-1")
    is_((code, a.count()), (1, {}), "outside the home region nothing is made")
    assert "home region eu-frankfurt-1" in said, said


def no_room_in_one_domain():
    a = Account(room=("AD-2",))
    code, said, told = run(a)
    is_((code, a.launches[0].availability_domain), (0, "AD-2"), "no room in the first availability domain: the second one")


def no_room_anywhere():
    a = Account(room=())
    code, said, told = run(a, {"NACRE_WAIT": "0"})
    is_((code, a.launches, told["machine"], told["address"]), (0, [], "waiting", "203-0-113-7.sslip.io"), "no room anywhere: the address is kept, the machine waits")
    assert "::warning" in said, said
    a.room = {"AD-1"}
    code, said, told = run(a, {"NACRE_ONLY_KEEP": "yes"})
    is_((code, len(a.launches), told["machine"]), (0, 1, "running"), "the timer's run makes the machine once there is room")
    is_(len(a.things["publicip"]), 1, "with the address from before")


def too_many_requests():
    paused = []
    om.time.sleep = lambda seconds: paused.append(seconds)
    a = Account()
    a.throttle = 1
    code, said, told = run(a)
    is_((code, len(a.launches), told["machine"], paused), (0, 1, "running", [om.AFTER_TOO_MANY]), "Oracle's 'too many requests' means a long pause, then another try")
    a = Account()
    a.throttle = 5
    code, said, told = run(a, {"NACRE_WAIT": "0"})
    is_((code, a.launches, told["machine"]), (0, [], "waiting"), "and when the time is up, the machine waits for the next run, no red run")
    om.time.sleep = lambda seconds: None


def only_keep_asks_for_nothing():
    a = Account()
    code, said, told = run(a, {"NACRE_ONLY_KEEP": "yes"})
    is_((code, a.launches, len(a.things["publicip"])), (0, [], 0), "the timer's run on an account nobody asked for: nothing")
    assert "Run the workflow Oracle by hand once" in said, said


def a_disk_left_behind():
    a = Account()
    ours = a.new("compartment", identity.Compartment, name="nacre", compartment_id=a.tenancy, lifecycle_state="ACTIVE")
    disk = a.new("bootvolume", core.BootVolume, display_name="nacre (Boot Volume)", size_in_gbs=150, lifecycle_state="AVAILABLE",
                 availability_domain="AD-2", compartment_id=ours.id)
    a.another_disk(50)
    code, said, told = run(a)
    d = a.launches[0]
    is_((code, d.source_details.source_type, d.source_details.boot_volume_id, d.availability_domain), (0, "bootVolume", disk.id, "AD-2"), "a disk of a machine that is gone: the new one starts from it, where it is")
    is_(len(a.things["bootvolume"]), 2, "and no new disk, so 150 and 50 GB fit")


def the_small_machine():
    a = Account(room=())
    code, said, told = run(a, {"NACRE_WAIT": "0"})
    is_((code, a.launches, told["machine"]), (0, [], "waiting"), "no room for Arm and no yes to a small machine: it waits")
    code, said, told = run(a, {"NACRE_WAIT": "0", "NACRE_SMALL_MACHINE": "yes"})
    d = a.launches[0]
    is_((code, len(a.launches), d.shape, d.shape_config, told["machine"]), (0, 1, om.SMALL_SHAPE, None, "running"), "with the yes, the small AMD machine comes once the Arm wait is over")
    is_((d.source_details.boot_volume_size_in_gbs, d.source_details.image_id), (50, "ocid1.image.oc1..amd"), "with the small disk and Ubuntu for AMD")
    assert "asking for the small one instead" in said and "Machine nacre: made" in said, said
    before = a.count()
    code, said, told = run(a, {"NACRE_SMALL_MACHINE": "yes"})
    is_((code, a.count(), told["machine"], "::warning" in said), (0, before, "running", False), "a second run keeps it, and it costs nothing")
    b = Account()
    code, said, told = run(b, {"NACRE_SMALL_MACHINE": "yes"})
    is_((code, b.launches[0].shape), (0, om.SHAPE), "with room for an Arm machine, the Arm machine comes, yes or no")
    c = Account(room=())
    c.another_small_machine()
    c.another_small_machine()
    code, said, told = run(c, {"NACRE_WAIT": "0", "NACRE_SMALL_MACHINE": "yes"})
    is_((code, c.launches), (1, []), "two small machines in the account already: a third would cost money")
    assert "small machines already" in said, said
    e = Account(room=())
    ours = e.new("compartment", identity.Compartment, name="nacre", compartment_id=e.tenancy, lifecycle_state="ACTIVE")
    e.new("bootvolume", core.BootVolume, display_name="nacre (Boot Volume)", size_in_gbs=150, lifecycle_state="AVAILABLE",
          availability_domain="AD-1", compartment_id=ours.id, image_id="ocid1.image.oc1..old")
    code, said, told = run(e, {"NACRE_WAIT": "0", "NACRE_SMALL_MACHINE": "yes"})
    is_((code, e.launches, told["machine"]), (0, [], "waiting"), "an Arm disk left behind: only an Arm machine can start from it, so it waits")
    f = Account()
    ours = f.new("compartment", identity.Compartment, name="nacre", compartment_id=f.tenancy, lifecycle_state="ACTIVE")
    disk = f.new("bootvolume", core.BootVolume, display_name="nacre (Boot Volume)", size_in_gbs=50, lifecycle_state="AVAILABLE",
                 availability_domain="AD-2", compartment_id=ours.id, image_id="ocid1.image.oc1..amd")
    code, said, told = run(f, {"NACRE_SMALL_MACHINE": "yes"})
    d = f.launches[0]
    is_((code, d.shape, d.shape_config, d.source_details.boot_volume_id), (0, om.SMALL_SHAPE, None, disk.id), "a small machine's disk left behind: a small machine starts from it, even with room for Arm")
    g = Account(room=())
    code, said, told = run(g, {"NACRE_SMALL_MACHINE": "yes"}, plan=True)
    is_((code, g.launches), (0, []), "a plan with the yes makes nothing")
    assert "or, when Oracle has no room for that" in said, said


def no_letsencrypt():
    a = Account()
    env = {"NACRE_LETSENCRYPT_TERMS": ""}
    code, said, told = run(a, env)
    is_((code, a.launches), (1, []), "no yes to Let's Encrypt: no machine")
    assert "NACRE_LETSENCRYPT_TERMS" in said


def own_names():
    a = Account()
    code, said, told = run(a, {"NACRE_NAME": "chat.example.org", "NACRE_TURN_NAME": "turn.example.org"})
    script = base64.b64decode(a.launches[0].metadata["user_data"]).decode()
    is_((code, told["address"], "\nname=chat.example.org\n" in script, "\nturn=turn.example.org\n" in script), (0, "chat.example.org", True, True), "own names go to the machine")
    b = Account()
    code, said, told = run(b, {"NACRE_NAME": "chat.example.org; rm -rf /", "NACRE_TURN_NAME": "turn.example.org"})
    is_((code, b.launches, b.count()), (1, [], {}), "a name that isn't a host name stops everything")


if __name__ == "__main__":
    a = a_fresh_account()
    a_second_run(a)
    an_ssh_key(a)
    a_stopped_machine(a)
    a_plan()
    another_arm_machine()
    too_much_disk()
    the_wrong_region()
    no_room_in_one_domain()
    no_room_anywhere()
    too_many_requests()
    only_keep_asks_for_nothing()
    a_disk_left_behind()
    the_small_machine()
    no_letsencrypt()
    own_names()
    print("All good")
