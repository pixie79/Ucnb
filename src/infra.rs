//! The platform file turned into a CloudFormation template: everything jobs run on
//! (cluster, task definition, function, roles, log groups, schedule group, the history
//! bucket) and who is told when one fails. `ucnb jobs infra` prints it; deploying it is
//! the platform team's own pipeline's work.
//!
//! Resources are named from the ARNs already in the platform file, so the schedules
//! `ucnb jobs apply` makes point at what this template makes.

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use crate::schedule::{Access, HubStack, Infra};

/// The levels a job's `importance` can be, loudest first.
pub const LEVELS: [&str; 4] = ["critical", "high", "normal", "low"];
/// What SNS can deliver to without more resources. Slack: a channel's email address, or
/// through PagerDuty.
const PROTOCOLS: [&str; 5] = ["email", "email-json", "https", "sms", "sqs"];

/// Everything wrong with the `stack` section. Each starts with the file.
pub fn problems(infra: &Infra) -> Vec<String> {
    let Some(stack) = &infra.stack else {
        return hub_problems(infra);
    };
    let mut out = hub_problems(infra);
    let mut say = |problem: String| out.push(format!("infra/platform.yaml: stack: {problem}"));
    if stack.image.trim().is_empty() {
        say("image must be the job image's address in ECR".into());
    }
    // What is made is named from these: each must be a name and no more.
    let plain = |name: &str| !name.is_empty() && !name.contains([':', '/']);
    if let Some(lambda) = &infra.lambda
        && !lambda
            .function
            .split_once(":function:")
            .is_some_and(|(_, name)| plain(name))
    {
        say(format!(
            "lambda.function {:?} must end in :function:<name>, with no alias or version",
            lambda.function
        ));
    }
    if let Some(fargate) = &infra.fargate {
        for (what, arn, marker) in [
            ("cluster", &fargate.cluster, "cluster/"),
            (
                "task_definition",
                &fargate.task_definition,
                "task-definition/",
            ),
        ] {
            if !arn.split_once(marker).is_some_and(|(_, name)| plain(name)) {
                say(format!(
                    "fargate.{what} {arn:?} must end in {marker}<name>, with no revision"
                ));
            }
        }
    }
    if !infra.scheduler_role.contains(":role/") {
        say(format!(
            "scheduler_role {:?} must be a role's ARN",
            infra.scheduler_role
        ));
    }
    if let Some(network) = &stack.network {
        if !range_bits(&network.cidr).is_some_and(|bits| (16..=22).contains(&bits)) {
            say(format!(
                "network: cidr {:?} must be a block from /16 to /22, such as 10.40.0.0/16",
                network.cidr
            ));
        }
        if !(1..=3).contains(&network.zones) {
            say("network: zones must be 1, 2 or 3".into());
        }
    }
    for problem in access_problems(&stack.access) {
        say(problem);
    }
    // People's notebooks are the hub's alone: not a job's either.
    let notebooks = infra
        .hub
        .as_ref()
        .and_then(|hub| hub.notebooks_bucket.as_deref());
    for place in stack.access.read.iter().chain(&stack.access.write) {
        if notebooks.is_some() && notebooks == place.split('/').next() {
            say(format!(
                "access: {place:?} is the hub's notebooks bucket, which jobs are never given"
            ));
        }
    }
    for (level, subscribers) in &stack.alerts {
        if subscribers.is_empty() {
            say(format!(
                "alerts: {level}: name someone to tell, or leave the level out"
            ));
        }
        if !LEVELS.contains(&level.as_str()) {
            say(format!(
                "alerts: {level:?} is not an importance: use one of {}",
                LEVELS.join(", ")
            ));
        }
        for subscriber in subscribers {
            if !PROTOCOLS.contains(&subscriber.protocol.as_str()) {
                say(format!(
                    "alerts: {level}: protocol {:?} must be one of {}",
                    subscriber.protocol,
                    PROTOCOLS.join(", ")
                ));
            }
        }
    }
    out
}

/// What is wrong with what a role is given. Each thing it may reach is named: nothing
/// is given by a bare wildcard.
fn access_problems(access: &Access) -> Vec<String> {
    let mut out = Vec::new();
    for secret in &access.secrets {
        if !one_secret(secret) {
            out.push(format!(
                "access: secrets: {secret:?} must be one secret's ARN (its end may be -??????)"
            ));
        }
    }
    for place in access.read.iter().chain(&access.write) {
        let bucket = place.split('/').next().unwrap_or_default();
        // Nor anything CloudFormation would read as a reference to something else.
        if bucket.is_empty() || place.contains(['*', '?', ':', '$', '{', '}']) {
            out.push(format!(
                "access: {place:?} must be a bucket's name, or bucket/prefix, with no wildcards"
            ));
        }
    }
    out
}

/// One Secrets Manager secret's ARN. The six characters AWS adds may be wildcards;
/// nothing else may.
fn one_secret(arn: &str) -> bool {
    let named = arn.strip_suffix("-??????").unwrap_or(arn);
    // arn : partition : secretsmanager : region : account : secret : name, and no more.
    let parts: Vec<&str> = named.split(':').collect();
    let [
        "arn",
        partition,
        "secretsmanager",
        region,
        account,
        "secret",
        name,
    ] = parts[..]
    else {
        return false;
    };
    !named.contains(['*', '?'])
        && !partition.is_empty()
        && !region.is_empty()
        && account.len() == 12
        && account.chars().all(|c| c.is_ascii_digit())
        && !name.is_empty()
        // AWS ends every secret's ARN with - and six characters: without them (or the
        // wildcards for them) the ARN names nothing.
        && (arn.ends_with("-??????")
            || name.rsplit_once('-').is_some_and(|(before, end)| {
                !before.is_empty() && end.len() == 6 && end.chars().all(|c| c.is_ascii_alphanumeric())
            }))
}

/// The prefix length of an IPv4 address range, such as 10.0.0.0/8.
fn range_bits(range: &str) -> Option<u8> {
    let (address, bits) = range.split_once('/')?;
    address.parse::<std::net::Ipv4Addr>().ok()?;
    bits.parse::<u8>().ok().filter(|bits| *bits <= 32)
}

/// The policy statements for what `access` names.
fn may_reach(access: &Access) -> Vec<Value> {
    let mut may = Vec::new();
    if !access.secrets.is_empty() {
        may.push(json!({
            "Effect": "Allow", "Action": "secretsmanager:GetSecretValue", "Resource": access.secrets,
        }));
    }
    let s3 = |rest: &str| json!({"Fn::Sub": format!("arn:${{AWS::Partition}}:s3:::{rest}")});
    for (places, actions) in [
        (&access.read, vec!["s3:GetObject"]),
        (
            &access.write,
            vec!["s3:GetObject", "s3:PutObject", "s3:DeleteObject"],
        ),
    ] {
        for place in places {
            let (bucket, prefix) = place.split_once('/').unwrap_or((place, ""));
            let mut list =
                json!({"Effect": "Allow", "Action": "s3:ListBucket", "Resource": s3(bucket)});
            if !prefix.is_empty() {
                list["Condition"] = json!({"StringLike": {"s3:prefix": [format!("{prefix}*")]}});
            }
            may.push(list);
            may.push(json!({
                "Effect": "Allow", "Action": actions, "Resource": s3(&format!("{bucket}/{prefix}*")),
            }));
        }
    }
    may
}

/// A bucket nobody outside can read, encrypted, over TLS only, and kept when the stack
/// goes: the bucket and its policy, under `name` and `<name>Policy`.
fn private_bucket(name: &str, bucket: &str, kept_out: Vec<Value>) -> [(String, Value); 2] {
    let arn = json!({"Fn::GetAtt": [name, "Arn"]});
    let all = json!([arn, {"Fn::Sub": format!("${{{name}.Arn}}/*")}]);
    let mut refusals = vec![json!({
        "Effect": "Deny",
        "Principal": "*",
        "Action": "s3:*",
        "Resource": all,
        "Condition": {"Bool": {"aws:SecureTransport": "false"}},
    })];
    // Roles refused whatever their own policies say: a wide policy of the owner's
    // given to one of them must not open this bucket.
    if !kept_out.is_empty() {
        refusals.push(json!({
            "Effect": "Deny",
            "Principal": "*",
            "Action": "s3:*",
            "Resource": all,
            "Condition": {"ArnLike": {"aws:PrincipalArn": kept_out}},
        }));
    }
    [
        (
            name.to_owned(),
            json!({
                "Type": "AWS::S3::Bucket",
                "DeletionPolicy": "Retain",
                "UpdateReplacePolicy": "Retain",
                "Properties": {
                    "BucketName": bucket,
                    "PublicAccessBlockConfiguration": {
                        "BlockPublicAcls": true, "BlockPublicPolicy": true,
                        "IgnorePublicAcls": true, "RestrictPublicBuckets": true,
                    },
                    "BucketEncryption": {"ServerSideEncryptionConfiguration": [
                        {"ServerSideEncryptionByDefault": {"SSEAlgorithm": "AES256"}},
                    ]},
                },
            }),
        ),
        (
            format!("{name}Policy"),
            // Kept with the bucket: a kept bucket without it would take plain HTTP.
            json!({"Type": "AWS::S3::BucketPolicy", "DeletionPolicy": "Retain", "UpdateReplacePolicy": "Retain", "Properties": {
                "Bucket": {"Ref": name},
                "PolicyDocument": {"Version": "2012-10-17", "Statement": refusals},
            }}),
        ),
    ]
}

/// The name in an ARN: what follows `marker` (`:function:`, `cluster/`, …). `problems`
/// has refused an ARN that says more than a name (an alias, a revision).
fn name_in<'a>(arn: &'a str, marker: &str) -> &'a str {
    arn.split_once(marker).map_or(arn, |(_, name)| name)
}

fn role(name: Option<&str>, service: &str, managed: Vec<Value>, statements: Vec<Value>) -> Value {
    let mut properties = json!({
        "AssumeRolePolicyDocument": {"Version": "2012-10-17", "Statement": [{
            "Effect": "Allow",
            "Principal": {"Service": service},
            "Action": "sts:AssumeRole",
        }]},
    });
    if let Some(name) = name {
        // `platform/ucnb-scheduler` is the role ucnb-scheduler at the path /platform/.
        let (path, name) = name
            .rsplit_once('/')
            .map_or(("", name), |(path, name)| (path, name));
        properties["RoleName"] = json!(name);
        if !path.is_empty() {
            properties["Path"] = json!(format!("/{path}/"));
        }
    }
    if !managed.is_empty() {
        properties["ManagedPolicyArns"] = json!(managed);
    }
    if !statements.is_empty() {
        properties["Policies"] = json!([{
            "PolicyName": "ucnb",
            "PolicyDocument": {"Version": "2012-10-17", "Statement": statements},
        }]);
    }
    json!({"Type": "AWS::IAM::Role", "Properties": properties})
}

fn aws_policy(path: &str) -> Value {
    json!({"Fn::Sub": format!("arn:${{AWS::Partition}}:iam::aws:policy/{path}")})
}

/// The template, as JSON (which CloudFormation takes as it takes YAML).
pub fn template(infra: &Infra) -> Result<Value> {
    let stack = infra
        .stack
        .as_ref()
        .context("infra/platform.yaml has no stack section: what to make")?;
    if let Some(problem) = problems(infra).first() {
        bail!("{problem}");
    }
    let group = &infra.schedule_group;
    let mut made = Map::new();
    let mut add = |name: &str, resource: Value| {
        made.insert(name.to_owned(), resource);
    };
    let get = |name: &str, what: &str| json!({"Fn::GetAtt": [name, what]});
    let logs = |name: String| {
        json!({"Type": "AWS::Logs::LogGroup", "Properties": {
            "LogGroupName": name, "RetentionInDays": stack.log_retention_days,
        }})
    };

    // What a job itself may do: the policies named, what `access` names, and the run
    // history if it is here.
    let job_policies: Vec<Value> = stack.job_policies.iter().map(|arn| json!(arn)).collect();
    let mut job_may = may_reach(&stack.access);
    if let Some(bucket) = &stack.history_bucket {
        for (name, resource) in private_bucket("HistoryBucket", bucket, Vec::new()) {
            add(&name, resource);
        }
        job_may.push(json!({"Effect": "Allow", "Action": "s3:ListBucket", "Resource": get("HistoryBucket", "Arn")}));
        job_may.push(json!({
            "Effect": "Allow",
            "Action": ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"],
            "Resource": {"Fn::Sub": "${HistoryBucket.Arn}/*"},
        }));
    }

    add(
        "ScheduleGroup",
        json!({"Type": "AWS::Scheduler::ScheduleGroup", "Properties": {"Name": group}}),
    );
    // What the scheduler may start, and nothing else.
    let mut scheduler_may = Vec::new();
    // The log groups a failure is looked for in.
    let mut log_groups = Vec::new();

    if let Some(lambda) = &infra.lambda {
        let function = name_in(&lambda.function, ":function:");
        add("FunctionLogs", logs(format!("/aws/lambda/{function}")));
        let mut managed = vec![aws_policy("service-role/AWSLambdaBasicExecutionRole")];
        managed.extend(job_policies.clone());
        add(
            "FunctionRole",
            role(None, "lambda.amazonaws.com", managed, job_may.clone()),
        );
        add(
            "Function",
            json!({
                "Type": "AWS::Lambda::Function",
                "DependsOn": "FunctionLogs",
                "Properties": {
                    "FunctionName": function,
                    "PackageType": "Image",
                    "Code": {"ImageUri": stack.image},
                    "Architectures": ["arm64"],
                    "MemorySize": lambda.memory_mb,
                    "Timeout": lambda.timeout,
                    "Role": get("FunctionRole", "Arn"),
                },
            }),
        );
        // A job that fails is not run again behind the schedule's back.
        add(
            "FunctionRetries",
            json!({"Type": "AWS::Lambda::EventInvokeConfig", "Properties": {
                "FunctionName": {"Ref": "Function"}, "Qualifier": "$LATEST", "MaximumRetryAttempts": 0,
            }}),
        );
        scheduler_may.push(json!({
            "Effect": "Allow", "Action": "lambda:InvokeFunction", "Resource": get("Function", "Arn"),
        }));
        log_groups.push(("Function", "FunctionLogs"));
    }

    if let Some(fargate) = &infra.fargate {
        let family = name_in(&fargate.task_definition, "task-definition/");
        add(
            "Cluster",
            json!({"Type": "AWS::ECS::Cluster", "Properties": {
                "ClusterName": name_in(&fargate.cluster, "cluster/"),
            }}),
        );
        add("TaskLogs", logs(format!("/ecs/{family}")));
        add(
            "ExecutionRole",
            role(
                None,
                "ecs-tasks.amazonaws.com",
                vec![aws_policy("service-role/AmazonECSTaskExecutionRolePolicy")],
                Vec::new(),
            ),
        );
        add(
            "TaskRole",
            role(
                None,
                "ecs-tasks.amazonaws.com",
                job_policies.clone(),
                job_may.clone(),
            ),
        );
        add(
            "TaskDefinition",
            json!({"Type": "AWS::ECS::TaskDefinition", "Properties": {
                "Family": family,
                "RequiresCompatibilities": ["FARGATE"],
                "NetworkMode": "awsvpc",
                // The smallest size: each schedule sets its job's own.
                "Cpu": "256",
                "Memory": "512",
                "RuntimePlatform": {"CpuArchitecture": "ARM64", "OperatingSystemFamily": "LINUX"},
                "ExecutionRoleArn": get("ExecutionRole", "Arn"),
                "TaskRoleArn": get("TaskRole", "Arn"),
                "ContainerDefinitions": [{
                    "Name": fargate.container,
                    "Image": stack.image,
                    "Essential": true,
                    "LogConfiguration": {"LogDriver": "awslogs", "Options": {
                        "awslogs-group": {"Ref": "TaskLogs"},
                        "awslogs-region": {"Ref": "AWS::Region"},
                        "awslogs-stream-prefix": "job",
                    }},
                }],
            }}),
        );
        scheduler_may.push(json!({
            "Effect": "Allow",
            "Action": "ecs:RunTask",
            // Any revision of this family, on this cluster only.
            "Resource": {"Fn::Sub": format!(
                "arn:${{AWS::Partition}}:ecs:${{AWS::Region}}:${{AWS::AccountId}}:task-definition/{family}:*"
            )},
            "Condition": {"ArnEquals": {"ecs:cluster": get("Cluster", "Arn")}},
        }));
        scheduler_may.push(json!({
            "Effect": "Allow",
            "Action": "iam:PassRole",
            "Resource": [get("ExecutionRole", "Arn"), get("TaskRole", "Arn")],
            "Condition": {"StringEquals": {"iam:PassedToService": "ecs-tasks.amazonaws.com"}},
        }));
        log_groups.push(("Task", "TaskLogs"));
    }

    add(
        "SchedulerRole",
        role(
            Some(name_in(&infra.scheduler_role, ":role/")),
            "scheduler.amazonaws.com",
            Vec::new(),
            scheduler_may,
        ),
    );

    // Alerts: a topic for each importance that names someone, and an alarm on the
    // status line every job ends with (`{"ucnb_job":…,"status":…,"importance":…}`).
    let mut loudest = None;
    for level in LEVELS {
        let Some(subscribers) = stack.alerts.get(level) else {
            continue;
        };
        let title = format!("{}{}", level[..1].to_uppercase(), &level[1..]);
        let topic = format!("{title}Topic");
        loudest.get_or_insert(topic.clone());
        add(
            &topic,
            json!({"Type": "AWS::SNS::Topic", "Properties": {
                // A topic's name may not hold the `.` a schedule group's may.
                "TopicName": format!("{group}-{level}").replace('.', "-"),
                "Subscription": subscribers.iter().map(|s| json!({
                    "Protocol": s.protocol, "Endpoint": s.endpoint,
                })).collect::<Vec<_>>(),
            }}),
        );
        let metric = format!("{group}-failed-{level}");
        for (on, group_name) in &log_groups {
            add(
                &format!("{title}Failed{on}"),
                json!({"Type": "AWS::Logs::MetricFilter", "Properties": {
                    "LogGroupName": {"Ref": group_name},
                    "FilterPattern": format!("{{ ($.importance = \"{level}\") && ($.status != \"ok\") }}"),
                    "MetricTransformations": [{
                        "MetricNamespace": "ucnb", "MetricName": metric, "MetricValue": "1",
                    }],
                }}),
            );
        }
        add(
            &format!("{title}Alarm"),
            alarm(
                &metric,
                &format!(
                    "A ucnb job of importance {level} did not end ok. To see which and why: ucnb jobs status --failed"
                ),
                &topic,
            ),
        );
    }

    // A run the platform itself ended leaves no status line: those go to the loudest
    // topic there is, since which job it was is not known here.
    if let Some(topic) = &loudest {
        if infra.lambda.is_some() {
            let metric = format!("{group}-killed");
            add(
                "KilledFunction",
                json!({"Type": "AWS::Logs::MetricFilter", "Properties": {
                    "LogGroupName": {"Ref": "FunctionLogs"},
                    // What Lambda writes when it ends a run for time or memory.
                    "FilterPattern": "?\"Task timed out\" ?\"Runtime.ExitError\"",
                    "MetricTransformations": [{
                        "MetricNamespace": "ucnb", "MetricName": metric, "MetricValue": "1",
                    }],
                }}),
            );
            add(
                "KilledAlarm",
                alarm(
                    &metric,
                    "Lambda ended a ucnb job itself (its own time or memory limit): the job left no record. To see what is missing: ucnb jobs status --failed",
                    topic,
                ),
            );
        }
        if infra.fargate.is_some() {
            add(
                "KilledTask",
                json!({"Type": "AWS::Events::Rule", "Properties": {
                    "Description": "A ucnb job's task was stopped by the platform, or never started",
                    "EventPattern": {
                        "source": ["aws.ecs"],
                        "detail-type": ["ECS Task State Change"],
                        "detail": {
                            "clusterArn": [get("Cluster", "Arn")],
                            "lastStatus": ["STOPPED"],
                            // 1, 124 and 125 are ucnb's own: it has said why itself.
                            "$or": [
                                {"containers": {"exitCode": [{"anything-but": [0, 1, 124, 125]}]}},
                                {"stopCode": ["TaskFailedToStart"]},
                            ],
                        },
                    },
                    "Targets": [{"Arn": {"Ref": topic}, "Id": "topic"}],
                }}),
            );
            add(
                "KilledTaskMayTell",
                json!({"Type": "AWS::SNS::TopicPolicy", "Properties": {
                    "Topics": [{"Ref": topic}],
                    // A policy of our own replaces the one that let this account's
                    // alarms publish: say that again beside the rule.
                    "PolicyDocument": {"Version": "2012-10-17", "Statement": [{
                        "Effect": "Allow",
                        "Principal": {"Service": "events.amazonaws.com"},
                        "Action": "sns:Publish",
                        "Resource": {"Ref": topic},
                        // No Condition here: EventBridge cannot publish to a topic whose
                        // policy has one for it (AWS's own note).
                    }, {
                        "Effect": "Allow",
                        "Principal": {"Service": "cloudwatch.amazonaws.com"},
                        "Action": "sns:Publish",
                        "Resource": {"Ref": topic},
                        "Condition": {"ArnLike": {"aws:SourceArn": {"Fn::Sub":
                            "arn:${AWS::Partition}:cloudwatch:${AWS::Region}:${AWS::AccountId}:alarm:*"}}},
                    }]},
                }}),
            );
        }
    }

    // A network for Fargate jobs: nothing can reach in, and they reach out through one
    // NAT gateway, to HTTPS only.
    let mut outputs = Map::new();
    if let Some(network) = &stack.network {
        let tag = |name: &str| json!([{"Key": "Name", "Value": format!("{group}-{name}")}]);
        let zones = usize::from(network.zones);
        // One /24 for the NAT gateway's public subnet, then one per zone.
        let block =
            |n: usize| json!({"Fn::Select": [n, {"Fn::Cidr": [network.cidr, zones + 1, 8]}]});
        let zone = |n: usize| json!({"Fn::Select": [n, {"Fn::GetAZs": ""}]});
        add(
            "Network",
            json!({"Type": "AWS::EC2::VPC", "Properties": {
                "CidrBlock": network.cidr, "EnableDnsSupport": true, "EnableDnsHostnames": true,
                "Tags": tag("network"),
            }}),
        );
        add(
            "Gateway",
            json!({"Type": "AWS::EC2::InternetGateway", "Properties": {"Tags": tag("gateway")}}),
        );
        add(
            "GatewayAttached",
            json!({"Type": "AWS::EC2::VPCGatewayAttachment", "Properties": {
                "VpcId": {"Ref": "Network"}, "InternetGatewayId": {"Ref": "Gateway"},
            }}),
        );
        add(
            "PublicSubnet",
            json!({"Type": "AWS::EC2::Subnet", "Properties": {
                "VpcId": {"Ref": "Network"}, "CidrBlock": block(0), "AvailabilityZone": zone(0),
                "MapPublicIpOnLaunch": false, "Tags": tag("public"),
            }}),
        );
        add(
            "PublicRoutes",
            json!({"Type": "AWS::EC2::RouteTable", "Properties": {
                "VpcId": {"Ref": "Network"}, "Tags": tag("public"),
            }}),
        );
        add(
            "PublicWayOut",
            json!({"Type": "AWS::EC2::Route", "DependsOn": "GatewayAttached", "Properties": {
                "RouteTableId": {"Ref": "PublicRoutes"}, "DestinationCidrBlock": "0.0.0.0/0",
                "GatewayId": {"Ref": "Gateway"},
            }}),
        );
        add(
            "PublicSubnetRoutes",
            json!({"Type": "AWS::EC2::SubnetRouteTableAssociation", "Properties": {
                "SubnetId": {"Ref": "PublicSubnet"}, "RouteTableId": {"Ref": "PublicRoutes"},
            }}),
        );
        add(
            "NatAddress",
            json!({"Type": "AWS::EC2::EIP", "DependsOn": "GatewayAttached", "Properties": {"Domain": "vpc"}}),
        );
        add(
            "Nat",
            json!({"Type": "AWS::EC2::NatGateway", "Properties": {
                "SubnetId": {"Ref": "PublicSubnet"}, "AllocationId": get("NatAddress", "AllocationId"),
                "Tags": tag("nat"),
            }}),
        );
        add(
            "PrivateRoutes",
            json!({"Type": "AWS::EC2::RouteTable", "Properties": {
                "VpcId": {"Ref": "Network"}, "Tags": tag("private"),
            }}),
        );
        add(
            "PrivateWayOut",
            json!({"Type": "AWS::EC2::Route", "Properties": {
                "RouteTableId": {"Ref": "PrivateRoutes"}, "DestinationCidrBlock": "0.0.0.0/0",
                "NatGatewayId": {"Ref": "Nat"},
            }}),
        );
        let mut subnets = Vec::new();
        for n in 1..=zones {
            let name = format!("PrivateSubnet{n}");
            add(
                &name,
                json!({"Type": "AWS::EC2::Subnet", "Properties": {
                    "VpcId": {"Ref": "Network"}, "CidrBlock": block(n), "AvailabilityZone": zone(n - 1),
                    "MapPublicIpOnLaunch": false, "Tags": tag(&format!("private-{n}")),
                }}),
            );
            add(
                &format!("{name}Routes"),
                json!({"Type": "AWS::EC2::SubnetRouteTableAssociation", "Properties": {
                    "SubnetId": {"Ref": name}, "RouteTableId": {"Ref": "PrivateRoutes"},
                }}),
            );
            subnets.push(json!({"Ref": name}));
        }
        // S3 stays on AWS's own network, and is not paid for through the NAT gateway.
        add(
            "S3Endpoint",
            json!({"Type": "AWS::EC2::VPCEndpoint", "Properties": {
                "VpcId": {"Ref": "Network"}, "VpcEndpointType": "Gateway",
                "ServiceName": {"Fn::Sub": "com.amazonaws.${AWS::Region}.s3"},
                "RouteTableIds": [{"Ref": "PrivateRoutes"}],
            }}),
        );
        add(
            "JobsSecurityGroup",
            json!({"Type": "AWS::EC2::SecurityGroup", "Properties": {
                "GroupDescription": "ucnb jobs: nothing in, HTTPS out",
                "VpcId": {"Ref": "Network"},
                "SecurityGroupEgress": [{
                    "IpProtocol": "tcp", "FromPort": 443, "ToPort": 443, "CidrIp": "0.0.0.0/0",
                    "Description": "HTTPS out",
                }],
                "Tags": tag("jobs"),
            }}),
        );
        outputs.insert(
            "Subnets".into(),
            json!({
                "Description": "For fargate.subnets in infra/platform.yaml",
                "Value": {"Fn::Join": [",", subnets]},
            }),
        );
        outputs.insert(
            "SecurityGroup".into(),
            json!({
                "Description": "For fargate.security_groups in infra/platform.yaml",
                "Value": {"Ref": "JobsSecurityGroup"},
            }),
        );
    }

    if let Some(section) = &infra.hub {
        let (resources, more) = hub(
            infra,
            section,
            section.image.as_ref().unwrap_or(&stack.image),
        );
        for (name, resource) in resources {
            add(&name, resource);
        }
        outputs.extend(more);
    }

    let mut template = json!({
        "AWSTemplateFormatVersion": "2010-09-09",
        "Description": format!("ucnb jobs: where they run and who is told when one fails ({group}). Written by ucnb jobs infra: change infra/platform.yaml, not this."),
        "Resources": made,
    });
    if !outputs.is_empty() {
        template["Outputs"] = outputs.into();
    }
    Ok(template)
}

/// Resources or outputs, each under its name.
type Named = Vec<(String, Value)>;

/// The ports the hub and a session listen on.
const HUB_PORT: u16 = 8640;
const SESSION_PORT: u16 = 8642;

/// Everything wrong with the `hub` section. Each starts with the file.
fn hub_problems(infra: &Infra) -> Vec<String> {
    let Some(hub) = &infra.hub else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut say = |problem: String| out.push(format!("infra/platform.yaml: hub: {problem}"));
    let made = infra
        .stack
        .as_ref()
        .is_some_and(|stack| stack.network.is_some());
    if infra.stack.is_none() {
        say("needs a stack section beside it: the hub is made by the same template".into());
    }
    // Its names are its own: the jobs' cluster and task family are in the same template.
    if let Some(fargate) = &infra.fargate {
        let jobs = [
            name_in(&fargate.cluster, "cluster/"),
            name_in(&fargate.task_definition, "task-definition/"),
        ];
        let ours = [
            hub.name.clone(),
            format!("{}-service", hub.name),
            format!("{}-session", hub.name),
        ];
        if let Some(both) = ours.iter().find(|name| jobs.contains(&name.as_str())) {
            say(format!(
                "name {:?} gives it {both:?}, which the jobs already use: choose another",
                hub.name
            ));
        }
    }
    let plain = |name: &str| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    // A load balancer's name may not start or end with -, or start with internal-.
    let edges =
        hub.name.starts_with('-') || hub.name.ends_with('-') || hub.name.starts_with("internal-");
    if !plain(&hub.name) || hub.name.len() > 24 || edges {
        say(format!(
            "name {:?} may use letters, digits and - (not at either end, and not starting internal-), 24 at most",
            hub.name
        ));
    }
    if !hub.config.starts_with('/') {
        say("config must be the config file's full path inside the image".into());
    }
    if hub.domain.is_empty() || hub.domain.contains(['/', ':', ' ']) {
        say(format!(
            "domain {:?} must be a name, such as ucnb.example.com",
            hub.domain
        ));
    }
    if !hub.certificate.contains(":acm:") {
        say(format!(
            "certificate {:?} must be an ACM certificate's ARN",
            hub.certificate
        ));
    }
    // Who may reach the sign-in page is said, never assumed.
    if hub.allow.is_empty() {
        say("allow must list the address ranges let in, such as 10.0.0.0/8".into());
    }
    for range in &hub.allow {
        let bits = range_bits(range);
        if bits.is_none() {
            say(format!(
                "allow: {range:?} must be an address range, such as 10.0.0.0/8"
            ));
        }
        if bits == Some(0) && !hub.internet_facing {
            say(format!(
                "allow: {range:?} is everyone: say internet_facing: true if that is meant"
            ));
        }
    }
    match (&hub.vpc, made) {
        (None, false) => say("needs vpc and subnets, or a network under stack".into()),
        (Some(_), _) if hub.subnets.is_empty() => {
            say("subnets must list the private subnets it runs in".into())
        }
        (None, true) if !hub.subnets.is_empty() || !hub.load_balancer_subnets.is_empty() => {
            say("subnets are the stack's own when there is no vpc: leave them out".into())
        }
        _ => {}
    }
    // A load balancer needs two zones; one the internet reaches needs public subnets.
    let zones = infra
        .stack
        .as_ref()
        .and_then(|stack| stack.network.as_ref())
        .map_or(0, |n| n.zones);
    let distinct = |subnets: &[String]| {
        subnets
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    };
    if distinct(&hub.subnets) < hub.subnets.len()
        || distinct(&hub.load_balancer_subnets) < hub.load_balancer_subnets.len()
    {
        say("a subnet is listed twice".into());
    }
    let for_balancer = match distinct(&hub.load_balancer_subnets) {
        0 if hub.vpc.is_some() => distinct(&hub.subnets),
        0 => usize::from(zones),
        given => given,
    };
    if for_balancer < 2 {
        say("the load balancer needs subnets in two zones".into());
    }
    if hub.internet_facing && hub.load_balancer_subnets.is_empty() {
        say(
            "internet_facing needs load_balancer_subnets: public subnets of your own, in two zones"
                .into(),
        );
    }
    for (what, address) in [
        ("issuer", &hub.oidc.issuer),
        ("authorization_endpoint", &hub.oidc.authorization_endpoint),
        ("token_endpoint", &hub.oidc.token_endpoint),
        ("user_info_endpoint", &hub.oidc.user_info_endpoint),
    ] {
        if !address.starts_with("https://") {
            say(format!("oidc: {what} must start with https://"));
        }
    }
    if hub.oidc.client_id.is_empty() {
        say("oidc: client_id is empty".into());
    }
    if !one_secret(&hub.oidc.client_secret) || hub.oidc.client_secret.ends_with('?') {
        say("oidc: client_secret must be the whole ARN of the secret that holds it, never the secret itself".into());
    }
    if !hub.oidc.scope.split(' ').any(|scope| scope == "openid") {
        say("oidc: scope must include openid".into());
    }
    if fargate_size(hub.session.cpu, hub.session.memory_mb).is_none() {
        say(format!(
            "session: {} cpu with {} MB is not a Fargate size (1024 cpu takes 2048 to 8192 MB)",
            hub.session.cpu, hub.session.memory_mb
        ));
    }
    // These are written into the hub's settings as they stand.
    let word = |text: &str| {
        !text.is_empty()
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-.:".contains(c))
    };
    if !word(&hub.oidc.claim) {
        say(format!(
            "oidc: claim {:?} must be one of the person's details, such as email or sub",
            hub.oidc.claim
        ));
    }
    if !hub
        .domain
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    {
        say(format!(
            "domain {:?} may use letters, digits, . and -",
            hub.domain
        ));
    }
    // No dots: the hub reaches the bucket at a name S3's certificate must cover.
    if let Some(bucket) = &hub.notebooks_bucket
        && !((3..=63).contains(&bucket.len())
            && bucket
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
    {
        say(format!(
            "notebooks_bucket {bucket:?} may use lower-case letters, digits and -, 3 to 63 of them, and no dots"
        ));
    }
    for problem in access_problems(&hub.access) {
        say(problem);
    }
    // The hub alone reaches people's notebooks: a session given the bucket could read
    // everyone's.
    for place in hub.access.read.iter().chain(&hub.access.write) {
        if hub.notebooks_bucket.as_deref() == place.split('/').next() {
            say(format!(
                "access: {place:?} is the notebooks bucket, which sessions are never given"
            ));
        }
    }
    out
}

/// Whether Fargate runs a task of this size.
fn fargate_size(cpu: u32, memory_mb: u32) -> Option<()> {
    let (low, high, step) = match cpu {
        // The smallest comes in three sizes only.
        256 => return [512, 1024, 2048].contains(&memory_mb).then_some(()),
        512 => (1024, 4096, 1024),
        1024 => (2048, 8192, 1024),
        2048 => (4096, 16384, 1024),
        4096 => (8192, 30720, 1024),
        8192 => (16384, 61440, 4096),
        16384 => (32768, 122_880, 8192),
        _ => return None,
    };
    ((low..=high).contains(&memory_mb) && memory_mb.is_multiple_of(step)).then_some(())
}

/// The hub: a load balancer that signs people in, the hub's own service, and the task
/// each person's session runs as. Resources, then outputs.
fn hub(infra: &Infra, hub: &HubStack, image: &str) -> (Named, Named) {
    let name = &hub.name;
    let get = |name: &str, what: &str| json!({"Fn::GetAtt": [name, what]});
    let zones = infra
        .stack
        .as_ref()
        .and_then(|stack| stack.network.as_ref())
        .map_or(0, |n| n.zones);
    let (vpc, subnets): (Value, Vec<Value>) = match &hub.vpc {
        Some(vpc) => (json!(vpc), hub.subnets.iter().map(|s| json!(s)).collect()),
        // The network the stack makes.
        None => (
            json!({"Ref": "Network"}),
            (1..=zones)
                .map(|n| json!({"Ref": format!("PrivateSubnet{n}")}))
                .collect(),
        ),
    };
    let balancer_subnets: Vec<Value> = match hub.load_balancer_subnets.is_empty() {
        true => subnets.clone(),
        false => hub.load_balancer_subnets.iter().map(|s| json!(s)).collect(),
    };
    let https_out = json!({
        "IpProtocol": "tcp", "FromPort": 443, "ToPort": 443, "CidrIp": "0.0.0.0/0", "Description": "HTTPS out",
    });
    let group = |what: &str, ingress: Vec<Value>, egress: Vec<Value>| {
        let mut properties = json!({
            "GroupDescription": format!("{name}: {what}"),
            "VpcId": vpc,
            "SecurityGroupEgress": egress,
            "Tags": [{"Key": "Name", "Value": format!("{name}-{what}")}],
        });
        if !ingress.is_empty() {
            properties["SecurityGroupIngress"] = ingress.into();
        }
        json!({"Type": "AWS::EC2::SecurityGroup", "Properties": properties})
    };
    let from = |to: &str, source: &str, port: u16, why: &str| {
        json!({"Type": "AWS::EC2::SecurityGroupIngress", "Properties": {
            "GroupId": get(to, "GroupId"),
            "SourceSecurityGroupId": get(source, "GroupId"),
            "IpProtocol": "tcp", "FromPort": port, "ToPort": port, "Description": why,
        }})
    };
    let to = |target: &str, port: u16, why: &str| {
        json!({
            "IpProtocol": "tcp", "FromPort": port, "ToPort": port,
            "DestinationSecurityGroupId": get(target, "GroupId"), "Description": why,
        })
    };
    let logs = |group: String| {
        json!({"Type": "AWS::Logs::LogGroup", "Properties": {
            "LogGroupName": group, "RetentionInDays": hub.log_retention_days,
        }})
    };
    let container = |logs: &str, port: u16, more: Value| {
        let mut one = json!({
            "Name": "ucnb",
            "Image": image,
            "Essential": true,
            "PortMappings": [{"ContainerPort": port, "Protocol": "tcp"}],
            "LogConfiguration": {"LogDriver": "awslogs", "Options": {
                "awslogs-group": {"Ref": logs},
                "awslogs-region": {"Ref": "AWS::Region"},
                "awslogs-stream-prefix": "ucnb",
            }},
        });
        for (key, value) in more.as_object().into_iter().flatten() {
            one[key] = value.clone();
        }
        one
    };
    let task = |family: String, cpu: u32, memory_mb: u32, role: &str, container: Value| {
        json!({"Type": "AWS::ECS::TaskDefinition", "Properties": {
            "Family": family,
            "RequiresCompatibilities": ["FARGATE"],
            "NetworkMode": "awsvpc",
            "Cpu": cpu.to_string(),
            "Memory": memory_mb.to_string(),
            "RuntimePlatform": {"CpuArchitecture": "ARM64", "OperatingSystemFamily": "LINUX"},
            "ExecutionRoleArn": get("HubExecutionRole", "Arn"),
            "TaskRoleArn": get(role, "Arn"),
            "ContainerDefinitions": [container],
        }})
    };
    let session_family = format!("{name}-session");

    // What only this stack knows, laid over the config file in the image.
    let mut extra = format!(
        "[hub]\nlisten = \"0.0.0.0:{HUB_PORT}\"\npublic_url = \"https://{}\"\n\n\
         [hub.alb]\narn = \"${{HubLoadBalancer}}\"\nregion = \"${{AWS::Region}}\"\nclaim = \"{}\"\n\n\
         [hub.ecs]\nregion = \"${{AWS::Region}}\"\ncluster = \"{name}\"\ntask_definition = \"{session_family}\"\n\
         container = \"ucnb\"\nport = {SESSION_PORT}\nsubnets = [\"${{Subnets}}\"]\n\
         security_groups = [\"${{HubSessionSecurityGroup.GroupId}}\"]\n",
        hub.domain, hub.oidc.claim
    );
    // What the hub itself may do: start, find and stop its own sessions, and no more.
    let tasks = json!({"Fn::Sub": format!(
        "arn:${{AWS::Partition}}:ecs:${{AWS::Region}}:${{AWS::AccountId}}:task/{name}/*"
    )});
    let here = json!({"ArnEquals": {"ecs:cluster": get("HubCluster", "Arn")}});
    let mut hub_may = vec![
        json!({
            "Effect": "Allow", "Action": "ecs:RunTask",
            "Resource": {"Fn::Sub": format!(
                "arn:${{AWS::Partition}}:ecs:${{AWS::Region}}:${{AWS::AccountId}}:task-definition/{session_family}:*"
            )},
            "Condition": here,
        }),
        json!({"Effect": "Allow", "Action": ["ecs:DescribeTasks", "ecs:StopTask", "ecs:TagResource"], "Resource": tasks}),
        json!({"Effect": "Allow", "Action": "ecs:ListTasks", "Resource": "*", "Condition": here}),
        json!({
            "Effect": "Allow", "Action": "iam:PassRole",
            "Resource": [get("HubExecutionRole", "Arn"), get("HubSessionRole", "Arn")],
            "Condition": {"StringEquals": {"iam:PassedToService": "ecs-tasks.amazonaws.com"}},
        }),
    ];

    let mut made = Vec::new();
    let mut add = |name: &str, resource: Value| made.push((name.to_owned(), resource));
    if let Some(bucket) = &hub.notebooks_bucket {
        // Jobs and sessions are refused outright: not even a policy of the owner's own
        // gets them in.
        let mut kept_out = vec![get("HubSessionRole", "Arn")];
        if infra.lambda.is_some() {
            kept_out.push(get("FunctionRole", "Arn"));
        }
        if infra.fargate.is_some() {
            kept_out.push(get("TaskRole", "Arn"));
        }
        for (name, resource) in private_bucket("HubNotebooks", bucket, kept_out) {
            add(&name, resource);
        }
        // The hub alone: a session is never given a way in to other people's notebooks.
        hub_may.push(json!({"Effect": "Allow", "Action": "s3:ListBucket", "Resource": get("HubNotebooks", "Arn")}));
        hub_may.push(json!({
            "Effect": "Allow", "Action": ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"],
            "Resource": {"Fn::Sub": "${HubNotebooks.Arn}/notebooks/*"},
        }));
        extra.push_str(&format!(
            "\n[hub.notebooks]\nbucket = \"{bucket}\"\nregion = \"${{AWS::Region}}\"\nprefix = \"notebooks\"\n"
        ));
    }

    add(
        "HubCluster",
        json!({"Type": "AWS::ECS::Cluster", "Properties": {"ClusterName": name}}),
    );
    // The hub's own task runs in a cluster apart, so that what the hub may do to
    // tasks (describe, stop, tag) reaches sessions and never itself.
    add(
        "HubServiceCluster",
        json!({"Type": "AWS::ECS::Cluster", "Properties": {"ClusterName": format!("{name}-service")}}),
    );
    add("HubLogs", logs(format!("/ecs/{name}")));
    add("HubSessionLogs", logs(format!("/ecs/{session_family}")));

    // Three groups, each let in only from the one before it: people, the load balancer,
    // the hub, a session.
    add(
        "HubSessionSecurityGroup",
        group("session", Vec::new(), vec![https_out.clone()]),
    );
    add(
        "HubSecurityGroup",
        group(
            "hub",
            Vec::new(),
            vec![
                https_out.clone(),
                to("HubSessionSecurityGroup", SESSION_PORT, "To sessions"),
            ],
        ),
    );
    add("HubBalancerSecurityGroup", group(
        "balancer",
        hub.allow.iter().map(|range| json!({
            "IpProtocol": "tcp", "FromPort": 443, "ToPort": 443, "CidrIp": range, "Description": "People",
        })).collect(),
        // Out to the sign-in provider, and on to the hub.
        vec![https_out, to("HubSecurityGroup", HUB_PORT, "To the hub")],
    ));
    add(
        "HubFromBalancer",
        from(
            "HubSecurityGroup",
            "HubBalancerSecurityGroup",
            HUB_PORT,
            "From the load balancer",
        ),
    );
    add(
        "HubSessionFromHub",
        from(
            "HubSessionSecurityGroup",
            "HubSecurityGroup",
            SESSION_PORT,
            "From the hub",
        ),
    );

    add(
        "HubLoadBalancer",
        json!({"Type": "AWS::ElasticLoadBalancingV2::LoadBalancer", "Properties": {
            // No name of its own: one it could not be replaced under.
            "Type": "application",
            "Scheme": if hub.internet_facing { "internet-facing" } else { "internal" },
            "Subnets": balancer_subnets,
            "SecurityGroups": [get("HubBalancerSecurityGroup", "GroupId")],
            "LoadBalancerAttributes": [
                {"Key": "routing.http.drop_invalid_header_fields.enabled", "Value": "true"},
                // A long query keeps its connection.
                {"Key": "idle_timeout.timeout_seconds", "Value": "300"},
            ],
        }}),
    );
    add(
        "HubTargets",
        json!({"Type": "AWS::ElasticLoadBalancingV2::TargetGroup", "Properties": {
            // No name of its own: one it could not be replaced under.
            "VpcId": vpc,
            "Protocol": "HTTP",
            "Port": HUB_PORT,
            "TargetType": "ip",
            "HealthCheckPath": "/",
            // The hub answers a check that carries nobody's name with 401: it is up.
            "Matcher": {"HttpCode": "401"},
            "TargetGroupAttributes": [{"Key": "deregistration_delay.timeout_seconds", "Value": "30"}],
        }}),
    );
    add(
        "HubListener",
        json!({"Type": "AWS::ElasticLoadBalancingV2::Listener", "Properties": {
            "LoadBalancerArn": {"Ref": "HubLoadBalancer"},
            "Port": 443,
            "Protocol": "HTTPS",
            "SslPolicy": "ELBSecurityPolicy-TLS13-1-2-2021-06",
            "Certificates": [{"CertificateArn": hub.certificate}],
            // Nobody reaches the hub without signing in first.
            "DefaultActions": [
                {"Type": "authenticate-oidc", "Order": 1, "AuthenticateOidcConfig": {
                    "Issuer": hub.oidc.issuer,
                    "AuthorizationEndpoint": hub.oidc.authorization_endpoint,
                    "TokenEndpoint": hub.oidc.token_endpoint,
                    "UserInfoEndpoint": hub.oidc.user_info_endpoint,
                    "ClientId": hub.oidc.client_id,
                    // Read from Secrets Manager when the stack is made: never in this file.
                    "ClientSecret": format!("{{{{resolve:secretsmanager:{}:SecretString:client_secret}}}}", hub.oidc.client_secret),
                    "Scope": hub.oidc.scope,
                    "OnUnauthenticatedRequest": "authenticate",
                }},
                {"Type": "forward", "Order": 2, "TargetGroupArn": {"Ref": "HubTargets"}},
            ],
        }}),
    );

    add(
        "HubExecutionRole",
        role(
            None,
            "ecs-tasks.amazonaws.com",
            vec![aws_policy("service-role/AmazonECSTaskExecutionRolePolicy")],
            Vec::new(),
        ),
    );
    add(
        "HubRole",
        role(None, "ecs-tasks.amazonaws.com", Vec::new(), hub_may),
    );
    add(
        "HubSessionRole",
        role(
            None,
            "ecs-tasks.amazonaws.com",
            Vec::new(),
            may_reach(&hub.access),
        ),
    );
    add(
        "HubSessionTask",
        task(
            session_family.clone(),
            hub.session.cpu,
            hub.session.memory_mb,
            "HubSessionRole",
            container(
                "HubSessionLogs",
                SESSION_PORT,
                json!({
                    // A session needs the address too: Databricks sends the browser
                    // back to it after a sign-in.
                    "Environment": [
                        {"Name": "UCNB_CONFIG", "Value": hub.config},
                        {"Name": "UCNB_CONFIG_EXTRA", "Value": format!("[hub]\npublic_url = \"https://{}\"\n", hub.domain)},
                    ],
                }),
            ),
        ),
    );
    add(
        "HubTask",
        task(
            name.clone(),
            512,
            1024,
            "HubRole",
            container(
                "HubLogs",
                HUB_PORT,
                json!({
                    "Command": ["hub"],
                    "Environment": [
                        {"Name": "UCNB_CONFIG", "Value": hub.config},
                        {"Name": "UCNB_CONFIG_EXTRA", "Value": {"Fn::Sub": [extra, {
                            "Subnets": {"Fn::Join": ["\", \"", subnets]},
                        }]}},
                    ],
                }),
            ),
        ),
    );
    // In a network this stack makes, not before there is a way out of it: the image is
    // pulled, and the hub asks ECS for its sessions, before it listens.
    let mut service_waits_for: Vec<String> = [
        "HubListener",
        "HubFromBalancer",
        "HubSessionFromHub",
        "HubSessionTask",
    ]
    .map(String::from)
    .to_vec();
    if hub.vpc.is_none() {
        service_waits_for
            .extend(["PublicWayOut", "PublicSubnetRoutes", "PrivateWayOut"].map(String::from));
        service_waits_for.extend((1..=zones).map(|n| format!("PrivateSubnet{n}Routes")));
    }
    add(
        "HubService",
        json!({
            "Type": "AWS::ECS::Service",
            "DependsOn": service_waits_for,
            "Properties": {
                "ServiceName": name,
                "Cluster": {"Ref": "HubServiceCluster"},
                "TaskDefinition": {"Ref": "HubTask"},
                "DesiredCount": 1,
                "LaunchType": "FARGATE",
                // One hub for a cluster, never two: the old one stops before the new starts.
                "DeploymentConfiguration": {"MinimumHealthyPercent": 0, "MaximumPercent": 100},
                // Which ECS would otherwise switch on, and which needs room for a second.
                "AvailabilityZoneRebalancing": "DISABLED",
                "NetworkConfiguration": {"AwsvpcConfiguration": {
                    "Subnets": subnets,
                    "SecurityGroups": [get("HubSecurityGroup", "GroupId")],
                    "AssignPublicIp": "DISABLED",
                }},
                "LoadBalancers": [{
                    "ContainerName": "ucnb", "ContainerPort": HUB_PORT, "TargetGroupArn": {"Ref": "HubTargets"},
                }],
            },
        }),
    );
    let outputs = vec![(
        "HubAddress".to_owned(),
        json!({
            "Description": format!("Point {} at this", hub.domain),
            "Value": get("HubLoadBalancer", "DNSName"),
        }),
    )];
    (made, outputs)
}

/// A template of its own for the image repository, which must hold the image before
/// the function and task definition in the main template can be made.
pub fn repository(infra: &Infra) -> Result<Value> {
    let name = infra
        .stack
        .as_ref()
        .and_then(|stack| stack.repository.as_ref())
        .context("infra/platform.yaml has no repository under stack: the ECR repository to make")?;
    let mut properties = json!({
        "RepositoryName": name,
        // A tag, once pushed, is that image for good.
        "ImageTagMutability": "IMMUTABLE",
        "ImageScanningConfiguration": {"ScanOnPush": true},
        "EncryptionConfiguration": {"EncryptionType": "AES256"},
        "LifecyclePolicy": {"LifecyclePolicyText": json!({"rules": [{
            "rulePriority": 1,
            "description": "Keep the last 30 images",
            "selection": {"tagStatus": "any", "countType": "imageCountMoreThan", "countNumber": 30},
            "action": {"type": "expire"},
        }]}).to_string()},
    });
    if let Some(lambda) = &infra.lambda {
        // Lambda pulls the image itself, as this one function and no other.
        properties["RepositoryPolicyText"] = json!({"Version": "2012-10-17", "Statement": [{
            "Sid": "LambdaPulls",
            "Effect": "Allow",
            "Principal": {"Service": "lambda.amazonaws.com"},
            "Action": ["ecr:BatchGetImage", "ecr:GetDownloadUrlForLayer"],
            "Condition": {"StringLike": {"aws:sourceArn": lambda.function}},
        }]});
    }
    Ok(json!({
        "AWSTemplateFormatVersion": "2010-09-09",
        "Description": "ucnb jobs: the image repository. Written by ucnb jobs infra --repository: change infra/platform.yaml, not this.",
        "Resources": {"Repository": {
            "Type": "AWS::ECR::Repository",
            "DeletionPolicy": "Retain",
            "UpdateReplacePolicy": "Retain",
            "Properties": properties,
        }},
        "Outputs": {"Uri": {
            "Description": "Push the image here; stack.image is this with a tag",
            "Value": {"Fn::GetAtt": ["Repository", "RepositoryUri"]},
        }},
    }))
}

/// An alarm that tells a topic whenever a metric counts anything.
fn alarm(metric: &str, description: &str, topic: &str) -> Value {
    json!({"Type": "AWS::CloudWatch::Alarm", "Properties": {
        "AlarmName": metric,
        "AlarmDescription": description,
        "Namespace": "ucnb",
        "MetricName": metric,
        "Statistic": "Sum",
        "Period": 60,
        "EvaluationPeriods": 1,
        "Threshold": 0,
        "ComparisonOperator": "GreaterThanThreshold",
        "TreatMissingData": "notBreaching",
        "AlarmActions": [{"Ref": topic}],
    }})
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLATFORM: &str = include_str!("../examples/jobs-repo/infra/platform.yaml");

    /// Every `Ref` and `Fn::GetAtt` in a value, as the names they point at.
    fn pointed_at(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                for (key, inner) in map {
                    match (key.as_str(), inner) {
                        ("Ref", Value::String(name)) => out.push(name.clone()),
                        ("Fn::GetAtt", Value::Array(parts)) => {
                            out.push(parts[0].as_str().unwrap().to_owned())
                        }
                        ("DependsOn", Value::String(name)) => out.push(name.clone()),
                        _ => pointed_at(inner, out),
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|item| pointed_at(item, out)),
            _ => {}
        }
    }

    #[test]
    fn the_example_platform_becomes_a_template_that_holds_together() {
        let infra: Infra = serde_norway::from_str(PLATFORM).unwrap();
        assert!(problems(&infra).is_empty(), "{:?}", problems(&infra));
        let template = template(&infra).unwrap();
        let made = template["Resources"].as_object().unwrap();
        // Named as the platform file's ARNs name them, so the schedules find them.
        assert_eq!(made["Function"]["Properties"]["FunctionName"], "ucnb-jobs");
        assert_eq!(
            made["Function"]["Properties"]["Architectures"],
            json!(["arm64"])
        );
        assert_eq!(made["Cluster"]["Properties"]["ClusterName"], "ucnb");
        assert_eq!(made["TaskDefinition"]["Properties"]["Family"], "ucnb");
        assert_eq!(
            made["SchedulerRole"]["Properties"]["RoleName"],
            "ucnb-scheduler"
        );
        assert_eq!(made["ScheduleGroup"]["Properties"]["Name"], "ucnb-jobs");
        assert_eq!(made["HistoryBucket"]["DeletionPolicy"], "Retain");
        assert!(made.contains_key("HistoryBucketPolicy"));
        // What a job may reach is what the file names, for both platforms alike.
        let may = &made["TaskRole"]["Properties"]["Policies"][0]["PolicyDocument"]["Statement"];
        assert_eq!(
            may,
            &made["FunctionRole"]["Properties"]["Policies"][0]["PolicyDocument"]["Statement"]
        );
        let may = may.to_string();
        assert!(may.contains("secret:ucnb/databricks-??????"), "{may}");
        assert!(
            may.contains(":s3:::trading-landing/prices*")
                && may.contains(r#"{"s3:prefix":["prices*"]}"#),
            "{may}"
        );
        assert!(
            may.contains(":s3:::risk-results/*") && may.contains("s3:PutObject"),
            "{may}"
        );
        assert!(!may.contains(r#""Resource":"*""#), "{may}");
        // The example's network is its own: none is made.
        assert!(!made.contains_key("Network") && template["Outputs"].get("Subnets").is_none());
        let repository = repository(&infra).unwrap();
        let made_there = &repository["Resources"]["Repository"]["Properties"];
        assert_eq!(made_there["RepositoryName"], "ucnb");
        assert_eq!(made_there["ImageTagMutability"], "IMMUTABLE");
        assert_eq!(
            made_there["RepositoryPolicyText"]["Statement"][0]["Condition"]["StringLike"]["aws:sourceArn"],
            "arn:aws:lambda:eu-west-1:123456789012:function:ucnb-jobs"
        );
        // A topic, a filter on each platform's log and an alarm for each level named;
        // nothing for a level nobody is told about.
        for level in ["Critical", "High"] {
            for part in ["Topic", "FailedFunction", "FailedTask", "Alarm"] {
                assert!(
                    made.contains_key(&format!("{level}{part}")),
                    "{level}{part}"
                );
            }
        }
        assert!(
            !made
                .keys()
                .any(|name| name.starts_with("Normal") || name.starts_with("Low"))
        );
        assert_eq!(
            made["CriticalFailedTask"]["Properties"]["FilterPattern"],
            "{ ($.importance = \"critical\") && ($.status != \"ok\") }"
        );
        // What the platform ends itself goes to the loudest topic.
        assert_eq!(
            made["KilledAlarm"]["Properties"]["AlarmActions"],
            json!([{"Ref": "CriticalTopic"}])
        );
        assert_eq!(
            made["KilledTask"]["Properties"]["Targets"][0]["Arn"],
            json!({"Ref": "CriticalTopic"})
        );
        // Everything pointed at is there.
        let mut names = Vec::new();
        pointed_at(&template, &mut names);
        for name in names {
            assert!(
                made.contains_key(&name) || name.starts_with("AWS::"),
                "{name} is not made"
            );
        }
        let text = template.to_string();
        for sub in text.split("${").skip(1) {
            let name = sub.split(['}', '.']).next().unwrap();
            // `Subnets` is the hub's own: a name its Fn::Sub gives a value to.
            assert!(
                made.contains_key(name) || name.starts_with("AWS::") || name == "Subnets",
                "${{{name}}} is not made"
            );
        }
    }

    #[test]
    fn a_hub_is_made_behind_a_sign_in_and_given_its_own_settings() {
        let infra: Infra = serde_norway::from_str(PLATFORM).unwrap();
        let template = template(&infra).unwrap();
        let made = template["Resources"].as_object().unwrap();

        // Nobody reaches the hub without signing in, and the secret is not in the file.
        let listener = &made["HubListener"]["Properties"];
        assert_eq!(listener["Protocol"], "HTTPS");
        assert_eq!(listener["DefaultActions"][0]["Type"], "authenticate-oidc");
        assert_eq!(listener["DefaultActions"][1]["Type"], "forward");
        let sign_in = &listener["DefaultActions"][0]["AuthenticateOidcConfig"];
        assert_eq!(sign_in["OnUnauthenticatedRequest"], "authenticate");
        assert_eq!(
            sign_in["ClientSecret"],
            "{{resolve:secretsmanager:arn:aws:secretsmanager:eu-west-1:123456789012:secret:ucnb/hub-oidc-AbCdEf:SecretString:client_secret}}"
        );
        // Internal, and let in only from the ranges named; each group only from the
        // one before it.
        assert_eq!(made["HubLoadBalancer"]["Properties"]["Scheme"], "internal");
        let people = &made["HubBalancerSecurityGroup"]["Properties"]["SecurityGroupIngress"];
        assert_eq!(people.as_array().unwrap().len(), 1);
        assert_eq!(people[0]["CidrIp"], "10.0.0.0/8");
        for group in ["HubSecurityGroup", "HubSessionSecurityGroup"] {
            assert!(
                made[group]["Properties"]
                    .get("SecurityGroupIngress")
                    .is_none(),
                "{group}"
            );
        }
        let way_in = |name: &str| {
            let p = &made[name]["Properties"];
            (
                p["SourceSecurityGroupId"]["Fn::GetAtt"][0]
                    .as_str()
                    .unwrap()
                    .to_owned(),
                p["FromPort"].as_u64().unwrap(),
            )
        };
        assert_eq!(
            way_in("HubFromBalancer"),
            ("HubBalancerSecurityGroup".to_owned(), 8640)
        );
        assert_eq!(
            way_in("HubSessionFromHub"),
            ("HubSecurityGroup".to_owned(), 8642)
        );

        // The hub alone reaches the notebooks; a session reaches what is named.
        let may = |role: &str| {
            made[role]["Properties"]["Policies"][0]["PolicyDocument"]["Statement"].to_string()
        };
        assert!(may("HubRole").contains("HubNotebooks") && may("HubRole").contains("ecs:RunTask"));
        assert!(
            !may("HubSessionRole").contains("HubNotebooks")
                && !may("HubSessionRole").contains("ecs:")
        );
        assert!(may("HubSessionRole").contains("trading-landing/prices*"));
        // The hub's own task is in a cluster apart from the one it may act in, and the
        // session is told the address too.
        assert_eq!(
            made["HubService"]["Properties"]["Cluster"],
            json!({"Ref": "HubServiceCluster"})
        );
        assert!(
            may("HubRole").contains(":task/ucnb-hub/*")
                && !may("HubRole").contains("ucnb-hub-service")
        );
        let told =
            &made["HubSessionTask"]["Properties"]["ContainerDefinitions"][0]["Environment"][1];
        assert_eq!(
            told["Value"],
            "[hub]\npublic_url = \"https://ucnb.example.com\"\n"
        );
        assert_eq!(made["HubNotebooksPolicy"]["DeletionPolicy"], "Retain");
        // Jobs and sessions are refused the notebooks whatever policies they are given.
        let refused = &made["HubNotebooksPolicy"]["Properties"]["PolicyDocument"]["Statement"][1];
        assert_eq!(refused["Effect"], "Deny");
        let who: Vec<&str> = refused["Condition"]["ArnLike"]["aws:PrincipalArn"]
            .as_array()
            .unwrap()
            .iter()
            .map(|role| role["Fn::GetAtt"][0].as_str().unwrap())
            .collect();
        assert_eq!(who, ["HubSessionRole", "FunctionRole", "TaskRole"]);
        assert_eq!(
            made["HistoryBucketPolicy"]["Properties"]["PolicyDocument"]["Statement"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        for (cpu, memory_mb, sold) in [
            (256, 1536, false),
            (256, 2048, true),
            (1024, 4096, true),
            (1024, 1000, false),
        ] {
            assert_eq!(
                fargate_size(cpu, memory_mb).is_some(),
                sold,
                "{cpu} {memory_mb}"
            );
        }
        for (range, bits) in [
            ("10.0.0.0/8", Some(8)),
            ("not-an-ip/24", None),
            ("10.0.0.0/33", None),
            ("10.0.0.0", None),
        ] {
            assert_eq!(range_bits(range), bits, "{range}");
        }
        for (arn, one) in [
            (
                "arn:aws:secretsmanager:eu-west-1:123456789012:secret:a/b-AbCdEf",
                true,
            ),
            (
                "arn:aws:secretsmanager:eu-west-1:123456789012:secret:a-??????",
                true,
            ),
            ("arn:aws:s3:eu-west-1:123456789012:secret:a", false),
            (
                "arn:aws:secretsmanager:eu-west-1:123456789012:secret:a:SecretString:x",
                false,
            ),
            ("arn:aws:secretsmanager:eu-west-1:12345:secret:a", false),
            (
                "arn:aws:secretsmanager:eu-west-1:123456789012:secret:ucnb/databricks",
                false,
            ),
            (
                "arn:aws:secretsmanager:eu-west-1:123456789012:secret:-AbCdEf",
                false,
            ),
            (
                "arn:aws:secretsmanager:eu-west-1:123456789012:secret:",
                false,
            ),
        ] {
            assert_eq!(one_secret(arn), one, "{arn}");
        }
        // It is up when it refuses a check that names nobody, and only then.
        assert_eq!(
            made["HubTargets"]["Properties"]["Matcher"]["HttpCode"],
            "401"
        );
        assert!(made["HubLoadBalancer"]["Properties"].get("Name").is_none());
        let taken = PLATFORM.replace("name: ucnb-hub", "name: ucnb").replace(
            "write: [risk-results]",
            "write: [risk-results, ucnb-notebooks]",
        );
        let taken: Infra = serde_norway::from_str(&taken).unwrap();
        let said = problems(&taken).join("\n");
        assert!(
            said.contains("which the jobs already use")
                && said.contains("which jobs are never given"),
            "{said}"
        );
        assert_eq!(
            made["HubService"]["Properties"]["AvailabilityZoneRebalancing"],
            "DISABLED"
        );
        let dotted = PLATFORM.replace(
            "notebooks_bucket: ucnb-notebooks",
            "notebooks_bucket: ucnb.notebooks",
        );
        let dotted: Infra = serde_norway::from_str(&dotted).unwrap();
        assert!(problems(&dotted).join("\n").contains("and no dots"));
        let twice = PLATFORM.replace(
            "subnets: [subnet-0a1b2c3d, subnet-1a2b3c4d]",
            "subnets: [subnet-0a1b2c3d, subnet-0a1b2c3d]",
        );
        let twice: Infra = serde_norway::from_str(&twice).unwrap();
        let said = problems(&twice).join("\n");
        assert!(
            said.contains("listed twice") && said.contains("subnets in two zones"),
            "{said}"
        );
        // One hub for a cluster, never two.
        let service = &made["HubService"]["Properties"];
        assert_eq!(service["DesiredCount"], 1);
        assert_eq!(service["DeploymentConfiguration"]["MaximumPercent"], 100);
        assert_eq!(
            service["NetworkConfiguration"]["AwsvpcConfiguration"]["AssignPublicIp"],
            "DISABLED"
        );

        // What it is told of the place it runs in is a config the hub takes.
        let told = made["HubTask"]["Properties"]["ContainerDefinitions"][0]["Environment"]
            .as_array()
            .unwrap()
            .iter()
            .find(|one| one["Name"] == "UCNB_CONFIG_EXTRA")
            .unwrap();
        let text = told["Value"]["Fn::Sub"][0].as_str().unwrap();
        let text = text
            .replace(
                "${HubLoadBalancer}",
                "arn:aws:elasticloadbalancing:eu-west-1:1:loadbalancer/app/h/1",
            )
            .replace("${AWS::Region}", "eu-west-1")
            .replace("${Subnets}", "subnet-a\", \"subnet-b")
            .replace("${HubSessionSecurityGroup.GroupId}", "sg-1");
        assert!(!text.contains("${"), "{text}");
        let cfg = crate::config::Config::parse(&text).unwrap();
        assert_eq!(
            cfg.hub.public_url.as_deref(),
            Some("https://ucnb.example.com")
        );
        let ecs = cfg.hub.ecs.unwrap();
        assert_eq!(
            (ecs.cluster.as_str(), ecs.task_definition.as_str(), ecs.port),
            ("ucnb-hub", "ucnb-hub-session", 8642)
        );
        assert_eq!(ecs.subnets, ["subnet-a", "subnet-b"]);
        assert_eq!(cfg.hub.notebooks.unwrap().bucket, "ucnb-notebooks");
        assert_eq!(cfg.hub.alb.unwrap().claim, "email");
        assert_eq!(
            template["Outputs"]["HubAddress"]["Value"]["Fn::GetAtt"][0],
            "HubLoadBalancer"
        );

        // Mistakes are said: open to everyone by accident, a secret written down, no
        // way in named, a size Fargate does not run, one zone for the load balancer.
        let wrong = PLATFORM
            .replace("allow: [10.0.0.0/8]", "allow: [0.0.0.0/0]")
            .replace("client_secret: arn:aws:secretsmanager:eu-west-1:123456789012:secret:ucnb/hub-oidc-AbCdEf", "client_secret: s3cr3t")
            .replace("session: {cpu: 1024, memory_mb: 4096}", "session: {cpu: 1024, memory_mb: 1000}")
            .replace("subnets: [subnet-0a1b2c3d, subnet-1a2b3c4d]", "subnets: [subnet-0a1b2c3d]")
            .replace("token_endpoint: https://", "token_endpoint: http://")
            // No line ending in what is looked for: the file has Windows' own there.
            .replace("read: [trading-landing/prices]", "read: [trading-landing/prices, ucnb-notebooks/notebooks]")
            .replace("name: ucnb-hub", "name: internal-hub")
            .replace("write: [risk-results]", "write: [risk-results, '${HubNotebooks}/x']");
        let wrong: Infra = serde_norway::from_str(&wrong).unwrap();
        let said = problems(&wrong).join("\n");
        for part in [
            "is everyone: say internet_facing: true",
            "never the secret itself",
            "is not a Fargate size",
            "subnets in two zones",
            "token_endpoint must start with https://",
            "is the notebooks bucket, which sessions are never given",
            "not starting internal-",
            "with no wildcards",
        ] {
            assert!(said.contains(part), "{part}: {said}");
        }
        let none = PLATFORM.replace("allow: [10.0.0.0/8]", "allow: []");
        let none: Infra = serde_norway::from_str(&none).unwrap();
        assert!(
            problems(&none)
                .join("\n")
                .contains("allow must list the address ranges")
        );
    }

    #[test]
    fn a_platform_with_less_makes_less_and_mistakes_are_said() {
        // Lambda alone, nobody to tell, no bucket.
        let text = "region: eu-west-1\nschedule_group: g\nscheduler_role: arn:aws:iam::1:role/s\njob_root: /work\nlambda: {function: 'arn:aws:lambda:eu-west-1:1:function:f', memory_mb: 1024, timeout: 900}\nstack: {image: i}\n";
        let infra: Infra = serde_norway::from_str(text).unwrap();
        let made = template(&infra).unwrap();
        let mut names: Vec<&str> = made["Resources"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "Function",
                "FunctionLogs",
                "FunctionRetries",
                "FunctionRole",
                "ScheduleGroup",
                "SchedulerRole"
            ]
        );

        assert!(
            repository(&infra)
                .unwrap_err()
                .to_string()
                .contains("no repository")
        );

        // A network of its own: private subnets behind one NAT gateway, nothing in.
        let with = text.replace(
            "{image: i}",
            "{image: i, network: {cidr: 10.40.0.0/16, zones: 3}}",
        );
        let with: Infra = serde_norway::from_str(&with).unwrap();
        let networked = template(&with).unwrap();
        let made = networked["Resources"].as_object().unwrap();
        for name in [
            "Network",
            "Nat",
            "PrivateSubnet1",
            "PrivateSubnet3",
            "S3Endpoint",
            "JobsSecurityGroup",
        ] {
            assert!(made.contains_key(name), "{name}");
        }
        assert!(!made.contains_key("PrivateSubnet4"));
        let group = &made["JobsSecurityGroup"]["Properties"];
        assert!(group.get("SecurityGroupIngress").is_none());
        assert_eq!(group["SecurityGroupEgress"][0]["ToPort"], 443);
        assert_eq!(
            networked["Outputs"]["Subnets"]["Value"]["Fn::Join"][1]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        let mut names = Vec::new();
        pointed_at(&networked, &mut names);
        for name in names {
            assert!(
                made.contains_key(&name) || name.starts_with("AWS::"),
                "{name} is not made"
            );
        }

        // A role at a path keeps it; a group with a dot still names its topics rightly;
        // with a rule of its own on the topic, alarms may still publish to it.
        let pathed = include_str!("../examples/jobs-repo/infra/platform.yaml")
            .replace("role/ucnb-scheduler", "role/platform/ucnb-scheduler")
            .replace("schedule_group: ucnb-jobs", "schedule_group: ucnb.jobs");
        let pathed: Infra = serde_norway::from_str(&pathed).unwrap();
        let pathed = template(&pathed).unwrap();
        let made = &pathed["Resources"];
        assert_eq!(
            made["SchedulerRole"]["Properties"]["RoleName"],
            "ucnb-scheduler"
        );
        assert_eq!(made["SchedulerRole"]["Properties"]["Path"], "/platform/");
        assert_eq!(
            made["CriticalTopic"]["Properties"]["TopicName"],
            "ucnb-jobs-critical"
        );
        let may_tell =
            made["KilledTaskMayTell"]["Properties"]["PolicyDocument"]["Statement"].to_string();
        assert!(
            may_tell.contains("events.amazonaws.com")
                && may_tell.contains("cloudwatch.amazonaws.com"),
            "{may_tell}"
        );
        // EventBridge is refused by a topic whose grant to it carries a condition.
        let grants = &made["KilledTaskMayTell"]["Properties"]["PolicyDocument"]["Statement"];
        assert!(grants[0].get("Condition").is_none() && grants[1].get("Condition").is_some());

        // An ARN that says more than a name would make one thing and schedule another.
        let aliased: Infra =
            serde_norway::from_str(&text.replace("function:f'", "function:f:prod'")).unwrap();
        assert!(
            problems(&aliased)
                .join("\n")
                .contains("with no alias or version")
        );
        let revised = include_str!("../examples/jobs-repo/infra/platform.yaml")
            .replace("task-definition/ucnb", "task-definition/ucnb:7");
        let revised: Infra = serde_norway::from_str(&revised).unwrap();
        assert!(problems(&revised).join("\n").contains("with no revision"));

        let none: Infra = serde_norway::from_str(&text.replace("stack: {image: i}\n", "")).unwrap();
        assert!(
            template(&none)
                .unwrap_err()
                .to_string()
                .contains("no stack section")
        );
        let wrong = text.replace("{image: i}", "{image: i, alerts: {urgent: [], high: [{protocol: slack, endpoint: x}]}, network: {cidr: 10.0.0.0/8, zones: 4}, access: {secrets: ['*', 'arn:aws:secretsmanager:eu-west-1:1:secret:*', 'arn:aws:secretsmanager:eu-west-1:1:secret:ucnb/*', 'arn:aws:secretsmanager:*:1:secret:a-??????', 'arn:aws:secretsmanager:eu-west-1:1:secret:-??????'], read: ['*'], write: ['b/*']}}");
        let wrong: Infra = serde_norway::from_str(&wrong).unwrap();
        let said = problems(&wrong).join("\n");
        assert!(
            said.contains("\"urgent\" is not an importance") && said.contains("protocol \"slack\""),
            "{said}"
        );
        assert!(
            said.contains("alerts: urgent: name someone to tell"),
            "{said}"
        );
        assert!(template(&wrong).is_err());
        assert!(
            said.contains("from /16 to /22") && said.contains("zones must be"),
            "{said}"
        );
        assert_eq!(
            said.matches("must be one secret's ARN").count(),
            5,
            "{said}"
        );
        assert_eq!(said.matches("with no wildcards").count(), 2, "{said}");
    }
}
